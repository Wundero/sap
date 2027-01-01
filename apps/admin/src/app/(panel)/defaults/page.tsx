import { Badge } from "@sam-audio/ui";
import {
  RESET_UNITS,
  canWriteTenants,
} from "@/lib/operations";
import { formatUsd, readParam, type SearchParams } from "@/lib/reporting";
import { createPanelAdminClient } from "@/lib/server/admin-client";
import { requirePageSession } from "@/lib/server/page-session";
import { loadReport } from "@/lib/server/reporting";
import { updateSpendDefaultsAction } from "@/lib/server/actions/operations";
import { MutationForm } from "@/components/mutation-form";
import {
  PageNotice,
  ReadOnlyNote,
  TextArea,
} from "@/components/operation-ui";
import {
  FilterField,
  NativeSelect,
  PageHeader,
  ReportError,
  Section,
  StatCard,
  TextFilter,
} from "@/components/report-ui";

export const dynamic = "force-dynamic";

export default async function DefaultsPage({
  searchParams,
}: {
  searchParams: Promise<SearchParams>;
}) {
  const session = await requirePageSession();
  const params = await searchParams;
  const notice = readParam(params, "notice");
  const error = readParam(params, "error");
  const canWrite = canWriteTenants(session.role);
  const client = createPanelAdminClient(session);
  const defaults = await loadReport(() => client.getAdminSpendDefaults());

  return (
    <div className="space-y-6">
      <PageHeader
        title="Defaults"
        description="Spend limit, reset period and alert defaults for new tenants. Changes affect only new tenants unless 'apply to existing' is explicitly checked."
      />
      <PageNotice notice={notice} error={error} />
      {!canWrite ? (
        <ReadOnlyNote>
          Your role can view spend defaults but cannot change them. Updating
          defaults needs the operator or owner role.
        </ReadOnlyNote>
      ) : null}

      {!defaults.ok ? (
        <ReportError
          title="Could not load spend defaults"
          message={defaults.error}
          retryHref="/defaults"
        />
      ) : (
        <>
          <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
            <StatCard
              label="Default admin spend limit"
              value={
                defaults.data.admin_limit_usd
                  ? formatUsd(defaults.data.admin_limit_usd)
                  : "Unlimited"
              }
              detail="Admin maximum snapshotted onto new tenants"
            />
            <StatCard
              label="Default tenant self-limit"
              value={
                defaults.data.tenant_limit_usd
                  ? formatUsd(defaults.data.tenant_limit_usd)
                  : "Unlimited"
              }
              detail="Tenant self-limit default"
            />
            <StatCard
              label="Reset period"
              value={`${defaults.data.period_length} ${defaults.data.period_unit}${defaults.data.period_length === 1 ? "" : "s"}`}
              detail={`Starts ${defaults.data.period_start_date}`}
            />
            <StatCard
              label="Alert amounts"
              value={
                defaults.data.alert_amounts_usd.length > 0
                  ? defaults.data.alert_amounts_usd
                      .map((amount) => formatUsd(amount))
                      .join(", ")
                  : "None"
              }
              detail={`Updated ${defaults.data.updated_at}`}
            />
          </div>

          <Section
            title="New-tenant defaults"
            description="Enter blank for unlimited. Alert amounts are comma or newline separated. Applying to existing tenants updates their limits and schedules the new reset period for their next reset."
          >
            <MutationForm
              action={updateSpendDefaultsAction}
              submitLabel="Save defaults"
              disabled={!canWrite}
              disabledNote="Read-only: updating spend defaults needs the operator or owner role."
              confirmEffect="Saves spend defaults for new tenants. If apply to existing is checked, every existing tenant also gets the new limits and scheduled reset period."
              danger
              hidden={{ return_to: "/defaults" }}
            >
              <fieldset disabled={!canWrite} className="space-y-3">
                <div className="grid gap-3 sm:grid-cols-2">
                  <TextFilter
                    id="defaults-admin-limit"
                    name="admin_limit_usd"
                    label="Admin spend limit USD"
                    defaultValue={defaults.data.admin_limit_usd ?? ""}
                    placeholder="blank = unlimited"
                    hint="Blank means explicit unlimited."
                  />
                  <TextFilter
                    id="defaults-tenant-limit"
                    name="tenant_limit_usd"
                    label="Tenant self-limit USD"
                    defaultValue={defaults.data.tenant_limit_usd ?? ""}
                    placeholder="blank = unlimited"
                  />
                  <FilterField htmlFor="defaults-unit" label="Reset period unit">
                    <NativeSelect
                      id="defaults-unit"
                      name="period_unit"
                      defaultValue={defaults.data.period_unit}
                    >
                      {RESET_UNITS.map((unit) => (
                        <option key={unit} value={unit}>
                          {unit}
                        </option>
                      ))}
                    </NativeSelect>
                  </FilterField>
                  <TextFilter
                    id="defaults-length"
                    name="period_length"
                    type="number"
                    label="Reset period length"
                    defaultValue={String(defaults.data.period_length)}
                  />
                  <TextFilter
                    id="defaults-start"
                    name="period_start_date"
                    label="Period start date (YYYY-MM-DD)"
                    defaultValue={defaults.data.period_start_date}
                  />
                  <TextArea
                    id="defaults-alerts"
                    name="alert_amounts_usd"
                    label="Alert amounts USD"
                    defaultValue={defaults.data.alert_amounts_usd.join("\n")}
                    rows={3}
                    placeholder={"1\n100\n1000"}
                    hint="Leave empty to clear default alerts."
                  />
                  <TextFilter
                    id="defaults-reason"
                    name="reason"
                    label="Reason (audit trail)"
                    placeholder="optional"
                  />
                </div>
                <label className="flex items-start gap-2 text-xs">
                  <input
                    type="checkbox"
                    name="apply_to_existing"
                    value="1"
                    className="mt-0.5 size-4 rounded border-input accent-primary"
                  />
                  <span>
                    Apply to existing tenants too
                    <span className="block text-muted-foreground">
                      Explicitly updates existing tenants and schedules the new
                      reset period at their next reset. This is the dangerous
                      part of saving defaults.
                    </span>
                  </span>
                </label>
              </fieldset>
            </MutationForm>
            <div className="flex flex-wrap gap-2">
              <Badge variant="outline">New tenants only by default</Badge>
              <Badge variant="destructive">Apply to existing requires confirmation</Badge>
            </div>
          </Section>
        </>
      )}
    </div>
  );
}
