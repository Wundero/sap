import Link from "next/link";
import { Badge } from "@sam-audio/ui";
import {
  APP_SCOPES,
  COMPLIANCE_LEVELS,
  OAUTH_ALGORITHMS,
  OAUTH_CLIENT_TYPES,
  QUOTA_DIMENSIONS,
  RESET_UNITS,
  SPEND_RESET_PERIODS,
  TENANT_SCOPES,
  canWriteSettings,
  canWriteTenants,
  formatKeyValueNumbers,
} from "@/lib/operations";
import { formatNumber, formatUsd, readParam, type SearchParams } from "@/lib/reporting";
import { createPanelAdminClient } from "@/lib/server/admin-client";
import { requirePageSession } from "@/lib/server/page-session";
import { loadAllReport, loadReport } from "@/lib/server/reporting";
import {
  activateTenantAction,
  allowDestinationAction,
  allowSpeakerSourceAction,
  approveTenantAction,
  bindOidcIdentityAction,
  createAppKeyAction,
  createOAuthClientAction,
  createTenantAppAction,
  createTenantKeyAction,
  deleteAppAction,
  deleteOidcIdentityAction,
  deleteQuotaAction,
  deleteTenantAction,
  deleteTenantSettingsAction,
  rejectTenantAction,
  removeDestinationAction,
  removeSpeakerSourceAction,
  revokeKeyAction,
  revokeOAuthClientAction,
  rotateKeyAction,
  rotateOAuthClientAction,
  saveTenantSettingsAction,
  setQuotaAction,
  setTenantBudgetAlertsAction,
  setTenantSpendLimitAction,
  setTenantSpendPeriodAction,
  suspendTenantAction,
  updateAppNameAction,
  updateOidcIdentityAction,
  updateQuotaAction,
  updateTenantNameAction,
} from "@/lib/server/actions/tenants";
import { MutationForm } from "@/components/mutation-form";
import {
  PageNotice,
  ReadOnlyNote,
  TextArea,
} from "@/components/operation-ui";
import {
  EmptyState,
  FilterField,
  IdValue,
  NativeSelect,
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

export default async function TenantDetailPage({
  params,
  searchParams,
}: {
  params: Promise<{ tenantId: string }>;
  searchParams: Promise<SearchParams>;
}) {
  const session = await requirePageSession();
  const { tenantId } = await params;
  const query = await searchParams;
  const notice = readParam(query, "notice");
  const error = readParam(query, "error");
  const client = createPanelAdminClient(session);
  const returnHref = `/tenants/${tenantId}`;
  const canWriteTenantsFlag = canWriteTenants(session.role);
  const canWriteSettingsFlag = canWriteSettings(session.role);

  const tenantResult = await loadReport(() =>
    client.getTenant({ path: { tenant_id: tenantId } }),
  );

  if (!tenantResult.ok) {
    return (
      <div className="space-y-6">
        <PageHeader title="Tenant detail" description={returnHref} />
        <PageNotice notice={notice} error={error} />
        <ReportError
          title="Could not load tenant"
          message={tenantResult.error}
          retryHref={returnHref}
        />
        <Link href="/tenants" className="text-sm text-primary underline-offset-4 hover:underline">
          Back to tenants
        </Link>
      </div>
    );
  }

  const tenant = tenantResult.data;
  const [
    settingsResult,
    spendResult,
    alertsResult,
    alertHistoryResult,
    appsResult,
    tenantKeysResult,
    quotasResult,
    oauthResult,
    identitiesResult,
  ] = await Promise.all([
    loadReport(() =>
      client.getTenantSettings({ path: { tenant_id: tenantId } }),
    ),
    loadReport(() =>
      client.getAdminSpendLimit({ path: { tenant_id: tenantId } }),
    ),
    loadReport(() =>
      client.getAdminBudgetAlerts({ path: { tenant_id: tenantId } }),
    ),
    loadReport(() =>
      client.listAdminBudgetAlertHistory({ path: { tenant_id: tenantId } }),
    ),
    loadAllReport(
      (cursor) =>
        client.listApps({
          query: {
            tenant_id: tenantId,
            limit: 500,
            ...(cursor ? { cursor } : {}),
          },
        }),
      (page) => page.apps,
    ),
    loadAllReport(
      (cursor) =>
        client.listTenantKeys({
          path: { tenant_id: tenantId },
          query: { limit: 500, ...(cursor ? { cursor } : {}) },
        }),
      (page) => page.keys,
    ),
    loadAllReport(
      (cursor) =>
        client.listQuotas({
          query: {
            tenant_id: tenantId,
            limit: 500,
            ...(cursor ? { cursor } : {}),
          },
        }),
      (page) => page.policies,
    ),
    loadReport(() =>
      client.listOAuthClients({ query: { tenant_id: tenantId } }),
    ),
    loadAllReport(
      (cursor) =>
        client.listOidcIdentities({
          query: {
            limit: 500,
            include_disabled: true,
            ...(cursor ? { cursor } : {}),
          },
        }),
      (page) => page.identities,
    ),
  ]);

  const appDetails = appsResult.ok
    ? await Promise.all(
        appsResult.data.map(async (app) => {
          const [keys, destinations, sources] = await Promise.all([
            loadAllReport(
              (cursor) =>
                client.listAppKeys({
                  path: { app_id: app.id },
                  query: { limit: 500, ...(cursor ? { cursor } : {}) },
                }),
              (page) => page.keys,
            ),
            loadAllReport(
              (cursor) =>
                client.listDestinations({
                  path: { app_id: app.id },
                  query: { limit: 500, ...(cursor ? { cursor } : {}) },
                }),
              (page) => page.destinations,
            ),
            loadAllReport(
              (cursor) =>
                client.listSpeakerSources({
                  path: { app_id: app.id },
                  query: { limit: 500, ...(cursor ? { cursor } : {}) },
                }),
              (page) => page.sources,
            ),
          ]);
          return { app, keys, destinations, sources };
        }),
      )
    : [];

  const tenantIdentities = identitiesResult.ok
    ? identitiesResult.data.filter((identity) => identity.tenant_id === tenant.id)
    : [];

  return (
    <div className="space-y-6">
      <PageHeader
        title={tenant.name}
        description={`Tenant detail for ${tenant.id}. Everything the tenant panel can do for this tenant, using IDs in place of app names, user references and content.`}
      >
        <Link
          href="/tenants"
          className="text-xs text-primary underline-offset-4 hover:underline"
        >
          Back to tenants
        </Link>
        <Link
          href={`/usage?view=costs&tenant_id=${tenant.id}&step=day`}
          className="text-xs text-primary underline-offset-4 hover:underline"
        >
          Tenant usage and costs
        </Link>
        <Link
          href={`/audit?tenant_id=${tenant.id}`}
          className="text-xs text-primary underline-offset-4 hover:underline"
        >
          Tenant audit
        </Link>
      </PageHeader>
      <PageNotice notice={notice} error={error} />

      <Section
        title="Lifecycle"
        description="Tenant name and state with approve/reject/suspend/activate/delete controls. Deleting removes apps, credentials and content while keeping billing and audit records."
      >
        <div className="flex flex-wrap items-center gap-2 text-xs">
          <Badge variant="outline">
            ID <code>{tenant.id}</code>
          </Badge>
          <Badge
            variant={
              tenant.state === "active"
                ? "secondary"
                : tenant.state === "suspended" || tenant.state === "deleting"
                  ? "destructive"
                  : "outline"
            }
          >
            {tenant.state}
          </Badge>
          <span>Created {tenant.created_at}</span>
          <span>Updated {tenant.updated_at}</span>
        </div>
        {canWriteTenantsFlag ? (
          <div className="grid gap-4 lg:grid-cols-2">
            <MutationForm
              action={updateTenantNameAction}
              submitLabel="Update name"
              hidden={{ tenant_id: tenant.id, return_to: returnHref }}
            >
              <TextFilter
                id="tenant-detail-name"
                name="name"
                label="Tenant name"
                defaultValue={tenant.name}
              />
            </MutationForm>
            <div className="flex flex-wrap items-start gap-2">
              {tenant.state === "pending" ? (
                <>
                  <MutationForm
                    action={approveTenantAction}
                    submitLabel="Approve sign-up"
                    hidden={{ tenant_id: tenant.id, return_to: returnHref }}
                  />
                  <MutationForm
                    action={rejectTenantAction}
                    submitLabel="Reject sign-up"
                    danger
                    confirmEffect="Moves the pending tenant to rejected and sends the rejection notice. This cannot be undone from the panel."
                    hidden={{ tenant_id: tenant.id, return_to: returnHref }}
                  />
                </>
              ) : null}
              {tenant.state === "active" ? (
                <MutationForm
                  action={suspendTenantAction}
                  submitLabel="Suspend tenant"
                  danger
                  confirmEffect="Suspends the tenant immediately: live sessions close and authentication/new work is blocked."
                  hidden={{ tenant_id: tenant.id, return_to: returnHref }}
                />
              ) : null}
              {tenant.state === "suspended" ? (
                <MutationForm
                  action={activateTenantAction}
                  submitLabel="Activate tenant"
                  confirmEffect="Activates the tenant so credentials and new work are allowed again."
                  hidden={{ tenant_id: tenant.id, return_to: returnHref }}
                />
              ) : null}
              <MutationForm
                action={deleteTenantAction}
                submitLabel="Delete tenant"
                danger
                confirmEffect="Deletes the tenant's apps, credentials, content and audio. Billing and audit records are retained; deletion cannot be undone."
                hidden={{ tenant_id: tenant.id, return_to: returnHref }}
              />
            </div>
          </div>
        ) : (
          <ReadOnlyNote>
            Your role can view this tenant but cannot change lifecycle state.
            Tenant writes need the operator or owner role.
          </ReadOnlyNote>
        )}
      </Section>

      <Section
        title="Spend limit, reset period and alerts"
        description="Spend is counted at tenant price including markup for the current period. Accepted work finishes; new work is refused at the limit. Cost facts settle periodically, so spend can briefly lag."
      >
        {!spendResult.ok ? (
          <ReportError
            title="Could not load spend limit"
            message={spendResult.error}
            retryHref={returnHref}
          />
        ) : (
          <>
            <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
              <StatCard
                label="Current spend"
                value={formatUsd(spendResult.data.current_spend_usd)}
                detail={`Reserved expected ${formatUsd(spendResult.data.reserved_spend_usd)}`}
              />
              <StatCard
                label="Effective limit"
                value={
                  spendResult.data.effective_limit_usd
                    ? formatUsd(spendResult.data.effective_limit_usd)
                    : "Unlimited"
                }
                detail={`Admin ${spendResult.data.admin_limit_usd ? formatUsd(spendResult.data.admin_limit_usd) : "unlimited"} · tenant ${spendResult.data.tenant_limit_usd ? formatUsd(spendResult.data.tenant_limit_usd) : "unlimited"}`}
              />
              <StatCard
                label="Reset period"
                value={`${spendResult.data.period.length} ${spendResult.data.period.unit}${spendResult.data.period.length === 1 ? "" : "s"}`}
                detail={`Start ${spendResult.data.period.start_date} · next reset ${spendResult.data.period.next_reset_at}`}
              />
              <StatCard
                label="Pending period"
                value={
                  spendResult.data.pending_period
                    ? `${spendResult.data.pending_period.length} ${spendResult.data.pending_period.unit}`
                    : "None"
                }
                detail={
                  spendResult.data.pending_period
                    ? `Effective ${spendResult.data.pending_period.effective_at}`
                    : "No scheduled change"
                }
              />
            </div>
            {canWriteTenantsFlag ? (
              <div className="grid gap-4 lg:grid-cols-2">
                <MutationForm
                  action={setTenantSpendLimitAction}
                  submitLabel="Update spend limit"
                  confirmEffect="Sets or removes the tenant's admin spend maximum. It applies immediately to new work; accepted work always finishes and live sessions close when the limit is reached."
                  hidden={{ tenant_id: tenant.id, return_to: returnHref }}
                >
                  <TextFilter
                    id="tenant-spend-limit"
                    name="limit_usd"
                    label="Admin spend maximum USD (blank = unlimited)"
                    defaultValue={spendResult.data.admin_limit_usd ?? ""}
                    placeholder="100"
                  />
                  <TextFilter
                    id="tenant-spend-limit-reason"
                    name="reason"
                    label="Reason"
                    placeholder="optional"
                  />
                </MutationForm>
                <MutationForm
                  action={setTenantSpendPeriodAction}
                  submitLabel="Update reset period"
                  confirmEffect="Changes the reset period at the next reset by default. Checking 'start new period now' resets the current spend window immediately and clears any pending schedule."
                  hidden={{ tenant_id: tenant.id, return_to: returnHref }}
                >
                  <div className="grid gap-3 sm:grid-cols-2">
                    <FilterField htmlFor="tenant-period-unit" label="Unit">
                      <NativeSelect
                        id="tenant-period-unit"
                        name="unit"
                        defaultValue={spendResult.data.period.unit}
                      >
                        {RESET_UNITS.map((unit) => (
                          <option key={unit} value={unit}>
                            {unit}
                          </option>
                        ))}
                      </NativeSelect>
                    </FilterField>
                    <TextFilter
                      id="tenant-period-length"
                      name="length"
                      type="number"
                      label="Length"
                      defaultValue={String(spendResult.data.period.length)}
                    />
                    <TextFilter
                      id="tenant-period-start"
                      name="start_date"
                      label="Start date (YYYY-MM-DD)"
                      defaultValue={spendResult.data.period.start_date}
                    />
                    <TextFilter
                      id="tenant-period-reason"
                      name="reason"
                      label="Reason"
                      placeholder="optional"
                    />
                  </div>
                  <label className="flex items-center gap-2 text-xs">
                    <input
                      type="checkbox"
                      name="start_new_period_now"
                      value="1"
                      className="size-4 rounded border-input accent-primary"
                    />
                    Start a new period now (immediately resets current spend)
                  </label>
                </MutationForm>
              </div>
            ) : null}
          </>
        )}

        {!alertsResult.ok ? (
          <ReportError
            title="Could not load budget alerts"
            message={alertsResult.error}
            retryHref={returnHref}
          />
        ) : (
          <div className="space-y-3 rounded-lg border p-3">
            <h3 className="text-sm font-semibold">Budget alerts</h3>
            <div className="flex flex-wrap gap-2 text-xs">
              {alertsResult.data.alerts.length === 0 ? (
                <span className="text-muted-foreground">No alert amounts set.</span>
              ) : (
                alertsResult.data.alerts.map((alert) => (
                  <Badge
                    key={alert.amount_usd}
                    variant={alert.active ? "secondary" : "outline"}
                  >
                    {formatUsd(alert.amount_usd)} ·{" "}
                    {alert.active ? "active" : "inactive above limit"}
                  </Badge>
                ))
              )}
              <span className="text-muted-foreground">
                Current spend {formatUsd(alertsResult.data.current_spend_usd)} · effective limit{" "}
                {alertsResult.data.effective_limit_usd
                  ? formatUsd(alertsResult.data.effective_limit_usd)
                  : "unlimited"}
              </span>
            </div>
            {canWriteTenantsFlag ? (
              <MutationForm
                action={setTenantBudgetAlertsAction}
                submitLabel="Update budget alerts"
                hidden={{ tenant_id: tenant.id, return_to: returnHref }}
              >
                <TextArea
                  id="tenant-alert-amounts"
                  name="alert_amounts_usd"
                  label="Alert amounts USD (comma or newline separated)"
                  rows={3}
                  defaultValue={alertsResult.data.alerts
                    .map((alert) => alert.amount_usd)
                    .join("\n")}
                  placeholder={"1\n100\n1000"}
                />
                <TextFilter
                  id="tenant-alert-reason"
                  name="reason"
                  label="Reason"
                  placeholder="optional"
                />
              </MutationForm>
            ) : null}
            {alertHistoryResult.ok ? (
              alertHistoryResult.data.items.length === 0 ? (
                <p className="text-xs text-muted-foreground">No alerts triggered yet.</p>
              ) : (
                <TableWrap label="Budget alert history">
                  <TableHead>
                    <Th>Kind</Th>
                    <Th>Threshold</Th>
                    <Th>Limit</Th>
                    <Th>Spend</Th>
                    <Th>Period start</Th>
                    <Th>Triggered</Th>
                  </TableHead>
                  <tbody>
                    {alertHistoryResult.data.items.map((item) => (
                      <tr key={item.id} className="border-t">
                        <Td>{item.kind}</Td>
                        <Td>{item.threshold_usd ? formatUsd(item.threshold_usd) : "—"}</Td>
                        <Td>{item.limit_usd ? formatUsd(item.limit_usd) : "—"}</Td>
                        <Td>{formatUsd(item.current_spend_usd)}</Td>
                        <Td>{item.period_start}</Td>
                        <Td>{item.triggered_at}</Td>
                      </tr>
                    ))}
                  </tbody>
                </TableWrap>
              )
            ) : (
              <ReportError
                title="Could not load alert history"
                message={alertHistoryResult.error}
                retryHref={returnHref}
              />
            )}
          </div>
        )}
      </Section>

      <Section
        title="Compliance, limits, markup and storage permissions"
        description="Per-tenant overrides replace the deployment defaults when saved. Loosening compliance above the deployment default or shortening audit retention requires full owner permission and a reason; allowed models are validated against the pipeline."
      >
        {!settingsResult.ok ? (
          <ReportError
            title="Could not load tenant settings"
            message={settingsResult.error}
            retryHref={returnHref}
          />
        ) : (
          <div className="space-y-4">
            <div className="flex flex-wrap items-center gap-2 text-xs">
              <Badge variant="outline">
                Compliance {settingsResult.data.compliance_level ?? "deployment default"}
              </Badge>
              <Badge variant="outline">
                Spend reset {settingsResult.data.spend_reset_period ?? "deployment default"}
              </Badge>
              <Badge variant="outline">
                Markup{" "}
                {settingsResult.data.markup_bps !== null
                  ? `${settingsResult.data.markup_bps} bps`
                  : "deployment default"}
              </Badge>
              <span className="text-muted-foreground">
                Updated {settingsResult.data.updated_at}
                {settingsResult.data.updated_by
                  ? ` by ${settingsResult.data.updated_by}`
                  : ""}
              </span>
            </div>
            {canWriteSettingsFlag ? (
              <>
                <MutationForm
                  action={saveTenantSettingsAction}
                  submitLabel="Save tenant overrides"
                  confirmEffect="Replaces all per-tenant overrides with these values. Empty limits/retention/models reset those overrides. Loosening compliance requires owner permission and a reason."
                  hidden={{ tenant_id: tenant.id, return_to: returnHref }}
                >
                  <div className="grid gap-3 sm:grid-cols-2">
                    <TextArea
                      id="tenant-settings-limits"
                      name="limits"
                      label="Limits (dimension=limit per line, -1 unlimited)"
                      rows={4}
                      defaultValue={formatKeyValueNumbers(settingsResult.data.limits)}
                      placeholder={QUOTA_DIMENSIONS.map((dim) => `${dim}=100`).join("\n")}
                    />
                    <TextArea
                      id="tenant-settings-retention"
                      name="retention"
                      label="Retention overrides (class=seconds per line)"
                      rows={4}
                      defaultValue={formatKeyValueNumbers(settingsResult.data.retention)}
                      placeholder="recordings=2592000"
                    />
                    <TextArea
                      id="tenant-settings-models"
                      name="allowed_models"
                      label="Allowed models (one per line, blank = all)"
                      rows={2}
                      defaultValue={settingsResult.data.allowed_models.join("\n")}
                      placeholder="whisper-large@v3"
                    />
                    <div className="space-y-3">
                      <FilterField htmlFor="tenant-settings-period" label="Spend reset period override">
                        <NativeSelect
                          id="tenant-settings-period"
                          name="spend_reset_period"
                          defaultValue={settingsResult.data.spend_reset_period ?? ""}
                        >
                          <option value="">Inherit deployment default</option>
                          {SPEND_RESET_PERIODS.map((period) => (
                            <option key={period} value={period}>
                              {period}
                            </option>
                          ))}
                        </NativeSelect>
                      </FilterField>
                      <TextFilter
                        id="tenant-settings-markup"
                        name="markup_bps"
                        type="number"
                        label="Markup basis points (0..100000, blank inherit)"
                        defaultValue={
                          settingsResult.data.markup_bps !== null
                            ? String(settingsResult.data.markup_bps)
                            : ""
                        }
                      />
                      <FilterField htmlFor="tenant-settings-compliance" label="Compliance level override">
                        <NativeSelect
                          id="tenant-settings-compliance"
                          name="compliance_level"
                          defaultValue={settingsResult.data.compliance_level ?? ""}
                        >
                          <option value="">Inherit deployment default</option>
                          {COMPLIANCE_LEVELS.map((level) => (
                            <option key={level} value={level}>
                              {level}
                            </option>
                          ))}
                        </NativeSelect>
                      </FilterField>
                      <TextFilter
                        id="tenant-settings-reason"
                        name="reason"
                        label="Reason (required when loosening compliance)"
                        placeholder="Why change these overrides?"
                      />
                    </div>
                  </div>
                </MutationForm>
                <MutationForm
                  action={deleteTenantSettingsAction}
                  submitLabel="Delete tenant overrides"
                  danger
                  confirmEffect="Deletes all per-tenant settings overrides and resets tenant quota policies to deployment defaults. Tenant content and credentials are untouched."
                  hidden={{ tenant_id: tenant.id, return_to: returnHref }}
                />
              </>
            ) : (
              <ReadOnlyNote>
                Your role can view tenant overrides but cannot change them.
                Per-tenant settings writes need the operator or owner role.
              </ReadOnlyNote>
            )}
          </div>
        )}
      </Section>

      <Section
        title="Tenant API keys"
        description="Tenant-admin keys are shown by ID and principal ID only. Secrets are returned once on creation or rotation."
      >
        {!tenantKeysResult.ok ? (
          <ReportError
            title="Could not load tenant keys"
            message={tenantKeysResult.error}
            retryHref={returnHref}
          />
        ) : (
          <div className="space-y-3">
            {tenantKeysResult.data.length === 0 ? (
              <EmptyState>No tenant-level API keys.</EmptyState>
            ) : (
              <TableWrap label="Tenant API keys">
                <TableHead>
                  <Th>Key ID</Th>
                  <Th>Principal ID</Th>
                  <Th>Role</Th>
                  <Th>Scopes</Th>
                  <Th>Expires</Th>
                  <Th>Created</Th>
                  <Th>Last used</Th>
                  <Th>State</Th>
                  {canWriteTenantsFlag ? <Th>Actions</Th> : null}
                </TableHead>
                <tbody>
                  {tenantKeysResult.data.map((key) => (
                    <tr key={key.id} className="border-t align-top">
                      <Td>
                        <IdValue value={key.id} />
                      </Td>
                      <Td>
                        <IdValue value={key.principal_id} />
                      </Td>
                      <Td>{key.role}</Td>
                      <Td>{key.scopes.join(", ") || "—"}</Td>
                      <Td>{key.expires_at ?? "—"}</Td>
                      <Td>{key.created_at}</Td>
                      <Td>{key.last_used_at ?? "—"}</Td>
                      <Td>
                        <Badge variant={key.revoked_at ? "destructive" : "secondary"}>
                          {key.revoked_at ? "revoked" : "active"}
                        </Badge>
                      </Td>
                      {canWriteTenantsFlag ? (
                        <Td>
                          {key.revoked_at ? (
                            <span className="text-muted-foreground">—</span>
                          ) : (
                            <div className="flex min-w-44 flex-col gap-2">
                              <MutationForm
                                action={rotateKeyAction}
                                submitLabel="Rotate"
                                confirmEffect="Creates a replacement key and keeps the previous key valid for the overlap window. The new secret is shown once."
                                hidden={{ key_id: key.id }}
                              >
                                <TextFilter
                                  id={`tenant-key-overlap-${key.id}`}
                                  name="overlap_seconds"
                                  type="number"
                                  label="Overlap seconds"
                                  defaultValue="3600"
                                />
                              </MutationForm>
                              <MutationForm
                                action={revokeKeyAction}
                                submitLabel="Revoke"
                                danger
                                confirmEffect="Revokes this tenant key immediately and closes bound recording credentials."
                                hidden={{ key_id: key.id, return_to: returnHref }}
                              />
                            </div>
                          )}
                        </Td>
                      ) : null}
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
            {canWriteTenantsFlag ? (
              <MutationForm
                action={createTenantKeyAction}
                submitLabel="Create tenant key"
                hidden={{ tenant_id: tenant.id }}
              >
                <div className="grid gap-3 sm:grid-cols-2">
                  <TextFilter
                    id="tenant-key-scopes"
                    name="scopes"
                    label="Scopes (comma separated)"
                    placeholder={TENANT_SCOPES.join(",")}
                    hint={`Known tenant scopes: ${TENANT_SCOPES.join(", ")}`}
                  />
                  <TextFilter
                    id="tenant-key-expires"
                    name="expires_at"
                    label="Expires at (RFC 3339, optional)"
                    placeholder="2027-01-01T00:00:00Z"
                  />
                </div>
              </MutationForm>
            ) : null}
          </div>
        )}
      </Section>

      <Section
        title="Apps"
        description="Apps are shown by ID and principal ID only; app names are never displayed. Each app exposes keys, storage destination permissions and speaker source permissions."
      >
        {!appsResult.ok ? (
          <ReportError
            title="Could not load apps"
            message={appsResult.error}
            retryHref={returnHref}
          />
        ) : (
          <div className="space-y-4">
            {appsResult.data.length === 0 ? (
              <EmptyState>No apps for this tenant.</EmptyState>
            ) : (
              appDetails.map(({ app, keys, destinations, sources }) => (
                <div key={app.id} className="space-y-3 rounded-lg border p-3">
                  <div className="flex flex-wrap items-start justify-between gap-2">
                    <div className="space-y-1 text-xs">
                      <div className="flex flex-wrap items-center gap-2">
                        <Badge variant="outline">App ID</Badge>
                        <code className="text-[11px]">{app.id}</code>
                      </div>
                      <p className="text-muted-foreground">
                        Principal <IdValue value={app.principal_id} /> · created{" "}
                        {app.created_at}
                      </p>
                    </div>
                    {canWriteTenantsFlag ? (
                      <div className="flex flex-wrap items-start gap-2">
                        <MutationForm
                          action={updateAppNameAction}
                          submitLabel="Rename"
                          hidden={{ app_id: app.id, return_to: returnHref }}
                        >
                          <TextFilter
                            id={`app-rename-${app.id}`}
                            name="name"
                            label="New app name (never displayed)"
                            placeholder="New name"
                          />
                        </MutationForm>
                        <MutationForm
                          action={deleteAppAction}
                          submitLabel="Delete app"
                          danger
                          confirmEffect="Deletes this empty app and its credentials. Apps with content cannot be deleted until their content is removed."
                          hidden={{ app_id: app.id, return_to: returnHref }}
                        />
                      </div>
                    ) : null}
                  </div>

                  <div className="space-y-2">
                    <h3 className="text-xs font-semibold">App keys</h3>
                    {!keys.ok ? (
                      <ReportError
                        title="Could not load app keys"
                        message={keys.error}
                        retryHref={returnHref}
                      />
                    ) : keys.data.length === 0 ? (
                      <p className="text-xs text-muted-foreground">No app keys.</p>
                    ) : (
                      <TableWrap label={`App keys ${app.id}`}>
                        <TableHead>
                          <Th>Key ID</Th>
                          <Th>Role</Th>
                          <Th>Scopes</Th>
                          <Th>Expires</Th>
                          <Th>State</Th>
                          {canWriteTenantsFlag ? <Th>Actions</Th> : null}
                        </TableHead>
                        <tbody>
                          {keys.data.map((key) => (
                            <tr key={key.id} className="border-t align-top">
                              <Td>
                                <IdValue value={key.id} />
                              </Td>
                              <Td>{key.role}</Td>
                              <Td>{key.scopes.join(", ") || "—"}</Td>
                              <Td>{key.expires_at ?? "—"}</Td>
                              <Td>
                                <Badge variant={key.revoked_at ? "destructive" : "secondary"}>
                                  {key.revoked_at ? "revoked" : "active"}
                                </Badge>
                              </Td>
                              {canWriteTenantsFlag ? (
                                <Td>
                                  {key.revoked_at ? (
                                    <span className="text-muted-foreground">—</span>
                                  ) : (
                                    <div className="flex min-w-40 flex-col gap-2">
                                      <MutationForm
                                        action={rotateKeyAction}
                                        submitLabel="Rotate"
                                        confirmEffect="Issues a replacement key with the same scopes and keeps the old key valid for the overlap window. The new secret is shown once."
                                        hidden={{ key_id: key.id }}
                                      >
                                        <TextFilter
                                          id={`app-key-overlap-${key.id}`}
                                          name="overlap_seconds"
                                          type="number"
                                          label="Overlap seconds"
                                          defaultValue="3600"
                                        />
                                      </MutationForm>
                                      <MutationForm
                                        action={revokeKeyAction}
                                        submitLabel="Revoke"
                                        danger
                                        confirmEffect="Revokes this app key immediately and closes bound recording credentials."
                                        hidden={{ key_id: key.id, return_to: returnHref }}
                                      />
                                    </div>
                                  )}
                                </Td>
                              ) : null}
                            </tr>
                          ))}
                        </tbody>
                      </TableWrap>
                    )}
                    {canWriteTenantsFlag ? (
                      <MutationForm
                        action={createAppKeyAction}
                        submitLabel="Create app key"
                        hidden={{ app_id: app.id }}
                      >
                        <div className="grid gap-3 sm:grid-cols-3">
                          <FilterField htmlFor={`app-key-role-${app.id}`} label="Role">
                            <NativeSelect
                              id={`app-key-role-${app.id}`}
                              name="role"
                              defaultValue="member"
                            >
                              <option value="member">member</option>
                              <option value="viewer">viewer</option>
                            </NativeSelect>
                          </FilterField>
                          <TextFilter
                            id={`app-key-scopes-${app.id}`}
                            name="scopes"
                            label="Scopes (comma separated)"
                            placeholder="jobs:read,audio:write"
                            hint={`Known scopes: ${APP_SCOPES.join(", ")}`}
                          />
                          <TextFilter
                            id={`app-key-expires-${app.id}`}
                            name="expires_at"
                            label="Expires at (optional)"
                            placeholder="2027-01-01T00:00:00Z"
                          />
                        </div>
                      </MutationForm>
                    ) : null}
                  </div>

                  <div className="grid gap-3 lg:grid-cols-2">
                    <div className="space-y-2">
                      <h3 className="text-xs font-semibold">Storage destination permissions</h3>
                      {!destinations.ok ? (
                        <ReportError
                          title="Could not load destinations"
                          message={destinations.error}
                          retryHref={returnHref}
                        />
                      ) : destinations.data.length === 0 ? (
                        <p className="text-xs text-muted-foreground">
                          No destinations allowed; tenants cannot write recordings.
                        </p>
                      ) : (
                        <div className="flex flex-wrap gap-2">
                          {destinations.data.map((destination) => (
                            <div
                              key={destination.name}
                              className="flex items-center gap-2 rounded-lg border px-2 py-1 text-xs"
                            >
                              <code>{destination.name}</code>
                              {canWriteSettingsFlag ? (
                                <MutationForm
                                  action={removeDestinationAction}
                                  submitLabel="Remove"
                                  danger
                                  confirmEffect={`Removes storage destination permission '${destination.name}' from this app. New uploads to it are refused.`}
                                  hidden={{
                                    app_id: app.id,
                                    name: destination.name,
                                    return_to: returnHref,
                                  }}
                                />
                              ) : null}
                            </div>
                          ))}
                        </div>
                      )}
                      {canWriteSettingsFlag ? (
                        <MutationForm
                          action={allowDestinationAction}
                          submitLabel="Allow destination"
                          hidden={{ app_id: app.id, return_to: returnHref }}
                        >
                          <TextFilter
                            id={`destination-add-${app.id}`}
                            name="name"
                            label="Storage destination name"
                            placeholder="local"
                          />
                        </MutationForm>
                      ) : null}
                    </div>

                    <div className="space-y-2">
                      <h3 className="text-xs font-semibold">Speaker source permissions</h3>
                      {!sources.ok ? (
                        <ReportError
                          title="Could not load speaker sources"
                          message={sources.error}
                          retryHref={returnHref}
                        />
                      ) : sources.data.length === 0 ? (
                        <p className="text-xs text-muted-foreground">
                          No speaker sources allowed.
                        </p>
                      ) : (
                        <div className="flex flex-wrap gap-2">
                          {sources.data.map((source) => (
                            <div
                              key={source.name}
                              className="flex items-center gap-2 rounded-lg border px-2 py-1 text-xs"
                            >
                              <code>{source.name}</code>
                              {canWriteSettingsFlag ? (
                                <MutationForm
                                  action={removeSpeakerSourceAction}
                                  submitLabel="Remove"
                                  danger
                                  confirmEffect={`Removes speaker source permission '${source.name}' from this app.`}
                                  hidden={{
                                    app_id: app.id,
                                    name: source.name,
                                    return_to: returnHref,
                                  }}
                                />
                              ) : null}
                            </div>
                          ))}
                        </div>
                      )}
                      {canWriteSettingsFlag ? (
                        <MutationForm
                          action={allowSpeakerSourceAction}
                          submitLabel="Allow speaker source"
                          hidden={{ app_id: app.id, return_to: returnHref }}
                        >
                          <TextFilter
                            id={`speaker-add-${app.id}`}
                            name="name"
                            label="Speaker source name"
                            placeholder="enrollment"
                          />
                        </MutationForm>
                      ) : null}
                    </div>
                  </div>
                </div>
              ))
            )}
            {canWriteTenantsFlag ? (
              <MutationForm
                action={createTenantAppAction}
                submitLabel="Create app"
                hidden={{ tenant_id: tenant.id, return_to: returnHref }}
              >
                <TextFilter
                  id="tenant-app-name"
                  name="name"
                  label="App name (write-only; never displayed)"
                  placeholder="App name"
                />
              </MutationForm>
            ) : null}
          </div>
        )}
      </Section>

      <Section
        title="OAuth clients"
        description="OAuth clients by ID, app ID and type. Client names are never displayed. Create returns a one-time secret for secret clients; rotate supports an overlap."
      >
        {!oauthResult.ok ? (
          <ReportError
            title="Could not load OAuth clients"
            message={oauthResult.error}
            retryHref={returnHref}
          />
        ) : (
          <div className="space-y-3">
            {oauthResult.data.clients.length === 0 ? (
              <EmptyState>No OAuth clients for this tenant.</EmptyState>
            ) : (
              <TableWrap label="OAuth clients">
                <TableHead>
                  <Th>Client ID</Th>
                  <Th>App ID</Th>
                  <Th>Type</Th>
                  <Th>Scopes / algorithms</Th>
                  <Th>Configuration</Th>
                  <Th>State</Th>
                  {canWriteTenantsFlag ? <Th>Actions</Th> : null}
                </TableHead>
                <tbody>
                  {oauthResult.data.clients.map((oauthClient) => (
                    <tr key={oauthClient.id} className="border-t align-top">
                      <Td>
                        <IdValue value={oauthClient.id} />
                      </Td>
                      <Td>
                        <IdValue value={oauthClient.app_id} />
                      </Td>
                      <Td>{oauthClient.client_type}</Td>
                      <Td>
                        {oauthClient.allowed_scopes.join(", ") || "—"}
                        {oauthClient.allowed_algorithms.length > 0 ? (
                          <div className="text-[11px] text-muted-foreground">
                            alg: {oauthClient.allowed_algorithms.join(", ")}
                          </div>
                        ) : null}
                      </Td>
                      <Td className="text-[11px]">
                        {[
                          oauthClient.jwks_url ? `jwks ${oauthClient.jwks_url}` : null,
                          oauthClient.workload_issuer
                            ? `issuer ${oauthClient.workload_issuer}`
                            : null,
                          oauthClient.workload_audience
                            ? `audience ${oauthClient.workload_audience}`
                            : null,
                          oauthClient.workload_subject_patterns.length > 0
                            ? `subjects ${oauthClient.workload_subject_patterns.join(", ")}`
                            : null,
                          oauthClient.aws_role_arn ? `role ${oauthClient.aws_role_arn}` : null,
                          `${oauthClient.keys.length} keys`,
                          oauthClient.registration_source,
                        ]
                          .filter(Boolean)
                          .join(" · ") || "—"}
                      </Td>
                      <Td>
                        <Badge variant={oauthClient.revoked_at ? "destructive" : "secondary"}>
                          {oauthClient.revoked_at ? "revoked" : "active"}
                        </Badge>
                        <div className="text-[11px] text-muted-foreground">
                          {oauthClient.last_used_at ?? "never used"}
                        </div>
                      </Td>
                      {canWriteTenantsFlag ? (
                        <Td>
                          {oauthClient.revoked_at ? (
                            <span className="text-muted-foreground">—</span>
                          ) : (
                            <details className="space-y-3">
                              <summary className="cursor-pointer text-xs font-medium text-primary">
                                Manage
                              </summary>
                              <div className="mt-2 w-72 max-w-full space-y-3">
                                <MutationForm
                                  action={rotateOAuthClientAction}
                                  submitLabel="Rotate client"
                                  confirmEffect="Rotates the client secret or adds a replacement signing key and keeps the previous credential valid for the overlap window. New secrets are shown once."
                                  hidden={{ client_id: oauthClient.id }}
                                >
                                  <TextFilter
                                    id={`oauth-overlap-${oauthClient.id}`}
                                    name="overlap_seconds"
                                    type="number"
                                    label="Overlap seconds"
                                    defaultValue="3600"
                                  />
                                  <TextArea
                                    id={`oauth-jwk-${oauthClient.id}`}
                                    name="jwk"
                                    label="Replacement JWK JSON (private_key_jwt only)"
                                    rows={3}
                                    placeholder='{"kid":"k2","alg":"RS256","jwk":{...}}'
                                  />
                                </MutationForm>
                                <MutationForm
                                  action={revokeOAuthClientAction}
                                  submitLabel="Revoke client"
                                  danger
                                  confirmEffect="Revokes this OAuth client immediately. Existing tokens are rejected; this cannot be undone."
                                  hidden={{
                                    client_id: oauthClient.id,
                                    return_to: returnHref,
                                  }}
                                />
                              </div>
                            </details>
                          )}
                        </Td>
                      ) : null}
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
            {canWriteTenantsFlag ? (
              <MutationForm
                action={createOAuthClientAction}
                submitLabel="Create OAuth client"
                hidden={{ return_to: returnHref }}
              >
                <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
                  <TextFilter
                    id="tenant-oauth-app"
                    name="app_id"
                    label="App ID"
                    placeholder="UUID"
                    hint={
                      appsResult.ok && appsResult.data.length > 0
                        ? `Known app IDs: ${appsResult.data.map((app) => app.id).join(", ")}`
                        : undefined
                    }
                  />
                  <TextFilter
                    id="tenant-oauth-name"
                    name="name"
                    label="Client name (write-only; never displayed)"
                    placeholder="Client name"
                  />
                  <FilterField htmlFor="tenant-oauth-type" label="Client type">
                    <NativeSelect
                      id="tenant-oauth-type"
                      name="client_type"
                      defaultValue="secret"
                    >
                      {OAUTH_CLIENT_TYPES.map((type) => (
                        <option key={type} value={type}>
                          {type}
                        </option>
                      ))}
                    </NativeSelect>
                  </FilterField>
                  <TextFilter
                    id="tenant-oauth-scopes"
                    name="allowed_scopes"
                    label="Allowed app scopes (comma separated)"
                    placeholder="jobs:read,audio:write"
                  />
                  <TextFilter
                    id="tenant-oauth-algorithms"
                    name="allowed_algorithms"
                    label="Allowed algorithms (comma separated)"
                    placeholder={OAUTH_ALGORITHMS.join(",")}
                  />
                  <TextFilter
                    id="tenant-oauth-jwks-url"
                    name="jwks_url"
                    label="JWKS URL (optional)"
                    placeholder="https://issuer.example/jwks"
                  />
                  <TextFilter
                    id="tenant-oauth-issuer"
                    name="workload_issuer"
                    label="Workload issuer (optional)"
                  />
                  <TextFilter
                    id="tenant-oauth-audience"
                    name="workload_audience"
                    label="Workload audience (optional)"
                  />
                  <TextFilter
                    id="tenant-oauth-patterns"
                    name="workload_subject_patterns"
                    label="Subject patterns (comma separated)"
                  />
                  <TextFilter
                    id="tenant-oauth-role"
                    name="aws_role_arn"
                    label="AWS role ARN (optional)"
                    placeholder="arn:aws:iam::123456789012:role/app"
                  />
                  <TextArea
                    id="tenant-oauth-jwks"
                    name="jwks"
                    label="Registered public JWKs JSON array (optional)"
                    rows={3}
                    placeholder='[{"kid":"k1","alg":"RS256","jwk":{...}}]'
                  />
                </div>
              </MutationForm>
            ) : (
              <ReadOnlyNote>
                Your role can view OAuth clients but cannot change them.
                Tenant writes need the operator or owner role.
              </ReadOnlyNote>
            )}
          </div>
        )}
      </Section>

      <Section
        title="Quota policies"
        description="Tenant and app quota policies by policy ID. Per-user references are never shown, so only tenant and app scopes are editable here."
      >
        {!quotasResult.ok ? (
          <ReportError
            title="Could not load quotas"
            message={quotasResult.error}
            retryHref={returnHref}
          />
        ) : (
          <div className="space-y-3">
            {quotasResult.data.length === 0 ? (
              <EmptyState>No quota policies for this tenant.</EmptyState>
            ) : (
              <TableWrap label="Quota policies">
                <TableHead>
                  <Th>Policy ID</Th>
                  <Th>Scope</Th>
                  <Th>App ID</Th>
                  <Th>Dimension</Th>
                  <Th>Limit (-1 unlimited)</Th>
                  {canWriteTenantsFlag ? <Th>Actions</Th> : null}
                </TableHead>
                <tbody>
                  {quotasResult.data.map((policy) => (
                    <tr key={policy.id} className="border-t align-top">
                      <Td>
                        <IdValue value={policy.id} />
                      </Td>
                      <Td>{policy.scope_kind}</Td>
                      <Td>
                        <IdValue value={policy.app_id} />
                      </Td>
                      <Td>{policy.dimension}</Td>
                      <Td className="tabular-nums">{formatNumber(policy.limit_value, 0)}</Td>
                      {canWriteTenantsFlag ? (
                        <Td>
                          <div className="flex min-w-48 flex-col gap-2">
                            <MutationForm
                              action={updateQuotaAction}
                              submitLabel="Update"
                              hidden={{ policy_id: policy.id, return_to: returnHref }}
                            >
                              <TextFilter
                                id={`quota-limit-${policy.id}`}
                                name="limit_value"
                                type="number"
                                label="New limit (-1 unlimited)"
                                defaultValue={String(policy.limit_value)}
                              />
                            </MutationForm>
                            <MutationForm
                              action={deleteQuotaAction}
                              submitLabel="Delete"
                              danger
                              confirmEffect="Deletes this quota policy; work falls back to the next applicable default or unlimited."
                              hidden={{ policy_id: policy.id, return_to: returnHref }}
                            />
                          </div>
                        </Td>
                      ) : null}
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
            {canWriteTenantsFlag ? (
              <MutationForm
                action={setQuotaAction}
                submitLabel="Set quota policy"
                hidden={{ tenant_id: tenant.id, return_to: returnHref }}
              >
                <div className="grid gap-3 sm:grid-cols-3">
                  <TextFilter
                    id="tenant-quota-app"
                    name="app_id"
                    label="App ID (blank for tenant scope)"
                    placeholder="UUID"
                  />
                  <FilterField htmlFor="tenant-quota-dimension" label="Dimension">
                    <NativeSelect
                      id="tenant-quota-dimension"
                      name="dimension"
                      defaultValue="concurrent_jobs"
                    >
                      {QUOTA_DIMENSIONS.map((dimension) => (
                        <option key={dimension} value={dimension}>
                          {dimension}
                        </option>
                      ))}
                    </NativeSelect>
                  </FilterField>
                  <TextFilter
                    id="tenant-quota-limit"
                    name="limit_value"
                    type="number"
                    label="Limit (-1 unlimited)"
                    placeholder="2"
                  />
                </div>
              </MutationForm>
            ) : null}
          </div>
        )}
      </Section>

      <Section
        title="OIDC identity mappings"
        description="App OIDC identity mappings for this tenant shown by mapping ID, app ID and issuer. Subjects are write-only and never displayed after creation."
      >
        {!identitiesResult.ok ? (
          <ReportError
            title="Could not load OIDC identities"
            message={identitiesResult.error}
            retryHref={returnHref}
          />
        ) : (
          <div className="space-y-3">
            {tenantIdentities.length === 0 ? (
              <EmptyState>No OIDC identity mappings for this tenant.</EmptyState>
            ) : (
              <TableWrap label="OIDC identity mappings">
                <TableHead>
                  <Th>Identity ID</Th>
                  <Th>App ID</Th>
                  <Th>Issuer</Th>
                  <Th>Role / scopes</Th>
                  <Th>State</Th>
                  <Th>Created</Th>
                  {canWriteSettingsFlag ? <Th>Actions</Th> : null}
                </TableHead>
                <tbody>
                  {tenantIdentities.map((identity) => (
                    <tr key={identity.id} className="border-t align-top">
                      <Td>
                        <IdValue value={identity.id} />
                      </Td>
                      <Td>
                        <IdValue value={identity.app_id} />
                      </Td>
                      <Td>{identity.issuer}</Td>
                      <Td>
                        {identity.role} · {identity.scopes.join(", ") || "no scopes"}
                      </Td>
                      <Td>
                        <Badge variant={identity.disabled_at ? "destructive" : "secondary"}>
                          {identity.disabled_at ? "disabled" : "active"}
                        </Badge>
                      </Td>
                      <Td>{identity.created_at}</Td>
                      {canWriteSettingsFlag ? (
                        <Td>
                          <details className="space-y-2">
                            <summary className="cursor-pointer text-xs font-medium text-primary">
                              Manage
                            </summary>
                            <div className="mt-2 w-64 max-w-full space-y-3">
                              <MutationForm
                                action={updateOidcIdentityAction}
                                submitLabel="Update mapping"
                                hidden={{ identity_id: identity.id, return_to: returnHref }}
                              >
                                <FilterField htmlFor={`oidc-role-${identity.id}`} label="Role">
                                  <NativeSelect
                                    id={`oidc-role-${identity.id}`}
                                    name="role"
                                    defaultValue=""
                                  >
                                    <option value="">Keep current</option>
                                    <option value="member">member</option>
                                    <option value="viewer">viewer</option>
                                  </NativeSelect>
                                </FilterField>
                                <FilterField htmlFor={`oidc-disabled-${identity.id}`} label="Disabled state">
                                  <NativeSelect
                                    id={`oidc-disabled-${identity.id}`}
                                    name="disabled"
                                    defaultValue=""
                                  >
                                    <option value="">Keep current</option>
                                    <option value="false">enable</option>
                                    <option value="true">disable</option>
                                  </NativeSelect>
                                </FilterField>
                                <label className="flex items-center gap-2 text-xs">
                                  <input
                                    type="checkbox"
                                    name="set_scopes"
                                    value="1"
                                    className="size-4 rounded border-input accent-primary"
                                  />
                                  Replace scopes
                                </label>
                                <TextFilter
                                  id={`oidc-scopes-${identity.id}`}
                                  name="scopes"
                                  label="Scopes (comma separated)"
                                  defaultValue={identity.scopes.join(",")}
                                />
                              </MutationForm>
                              <MutationForm
                                action={deleteOidcIdentityAction}
                                submitLabel="Delete mapping"
                                danger
                                confirmEffect="Deletes this OIDC identity mapping. Authentication using that issuer/subject stops immediately."
                                hidden={{ identity_id: identity.id, return_to: returnHref }}
                              />
                            </div>
                          </details>
                        </Td>
                      ) : null}
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
            {canWriteSettingsFlag ? (
              <MutationForm
                action={bindOidcIdentityAction}
                submitLabel="Bind OIDC identity"
                hidden={{ return_to: returnHref }}
              >
                <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
                  <TextFilter
                    id="tenant-oidc-app"
                    name="app_id"
                    label="App ID"
                    placeholder="UUID"
                  />
                  <TextFilter
                    id="tenant-oidc-issuer"
                    name="issuer"
                    label="Issuer"
                    placeholder="https://issuer.example"
                  />
                  <TextFilter
                    id="tenant-oidc-subject"
                    name="subject"
                    label="Subject (write-only; never displayed)"
                    placeholder="subject id"
                  />
                  <FilterField htmlFor="tenant-oidc-role" label="Role">
                    <NativeSelect id="tenant-oidc-role" name="role" defaultValue="member">
                      <option value="member">member</option>
                      <option value="viewer">viewer</option>
                    </NativeSelect>
                  </FilterField>
                  <TextFilter
                    id="tenant-oidc-scopes"
                    name="scopes"
                    label="Scopes (comma separated)"
                    placeholder="jobs:read"
                  />
                </div>
              </MutationForm>
            ) : null}
          </div>
        )}
      </Section>
    </div>
  );
}
