import Link from "next/link";
import {
  auditHref,
  formatAuditValue,
  visibleModelAuditParameters,
  readParam,
  parseAdminAuditFilters,
  parseModelAuditFilters,
  type SearchParams,
} from "@/lib/reporting";
import { createPanelAdminClient } from "@/lib/server/admin-client";
import { requirePageSession } from "@/lib/server/page-session";
import { loadReport } from "@/lib/server/reporting";
import {
  EmptyState,
  FilterActions,
  FilterField,
  IdValue,
  NativeSelect,
  PageHeader,
  Pagination,
  ReportError,
  Section,
  TableHead,
  TableWrap,
  Td,
  TextFilter,
  Th,
} from "@/components/report-ui";

export const dynamic = "force-dynamic";

function AuditValue({ value }: { value: unknown }) {
  const text = formatAuditValue(value);
  if (text === "—") return <span className="text-muted-foreground">—</span>;
  return (
    <pre className="max-h-40 max-w-xs overflow-auto rounded bg-muted/50 p-1 text-[11px] whitespace-pre-wrap">
      {text}
    </pre>
  );
}

export default async function AuditPage({
  searchParams,
}: {
  searchParams: Promise<SearchParams>;
}) {
  const session = await requirePageSession();
  const params = await searchParams;
  const view = readParam(params, "view") === "model" ? "model" : "admin";
  const adminFilters = parseAdminAuditFilters(params);
  const modelFilters = parseModelAuditFilters(params);
  const client = createPanelAdminClient(session);

  const adminResult =
    view === "admin"
      ? await loadReport(() =>
          client.listAdminAudit({
            query: {
              tenant_id: adminFilters.tenantId || undefined,
              action: adminFilters.action || undefined,
              target_type: adminFilters.targetType || undefined,
              target_id: adminFilters.targetId || undefined,
              actor_principal_id: adminFilters.actorPrincipalId || undefined,
              actor_key_id: adminFilters.actorKeyId || undefined,
              reported_actor: adminFilters.reportedActor || undefined,
              after: adminFilters.from || undefined,
              before: adminFilters.to || undefined,
              cursor: adminFilters.cursor,
              limit: adminFilters.limit,
            },
          }),
        )
      : null;
  const modelResult =
    view === "model"
      ? await loadReport(() =>
          client.listAdminModelAudit({
            query: {
              tenant_id: modelFilters.tenantId || undefined,
              app_id: modelFilters.appId || undefined,
              session_id: modelFilters.sessionId || undefined,
              job_id: modelFilters.jobId || undefined,
              model: modelFilters.model || undefined,
              checksum: modelFilters.checksum || undefined,
              override:
                modelFilters.override === ""
                  ? undefined
                  : modelFilters.override === "true",
              purpose: modelFilters.purpose || undefined,
              after: modelFilters.from || undefined,
              before: modelFilters.to || undefined,
              cursor: modelFilters.cursor,
              limit: modelFilters.limit,
            },
          }),
        )
      : null;

  const retryHref = auditHref(
    view,
    view === "admin" ? adminFilters : modelFilters,
  );

  return (
    <div className="space-y-6">
      <PageHeader
        title="Audit"
        description="Admin changes and model audit records with filters and cursor pagination. Free-text, transcript, audio, user references and app names are never shown."
      />

      <nav aria-label="Audit view" className="flex flex-wrap gap-1">
        {(
          [
            ["admin", "Admin audit"],
            ["model", "Model audit"],
          ] as const
        ).map(([value, label]) => (
          <Link
            key={value}
            href={auditHref(value, value === "admin" ? adminFilters : modelFilters, {
              view: value,
              cursor: undefined,
            })}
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

      {view === "admin" ? (
        <>
          <form method="get" action="/audit" className="space-y-3 rounded-xl border p-3">
            <input type="hidden" name="view" value="admin" />
            <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
              <TextFilter
                id="audit-after"
                name="after"
                label="After (RFC 3339)"
                defaultValue={adminFilters.from}
                placeholder="2026-03-01T00:00:00Z"
              />
              <TextFilter
                id="audit-before"
                name="before"
                label="Before (RFC 3339)"
                defaultValue={adminFilters.to}
                placeholder="2026-04-01T00:00:00Z"
              />
              <TextFilter
                id="audit-tenant"
                name="tenant_id"
                label="Tenant ID"
                defaultValue={adminFilters.tenantId}
                placeholder="UUID"
              />
              <TextFilter
                id="audit-action"
                name="action"
                label="Action"
                defaultValue={adminFilters.action}
                placeholder="costs.price.set"
              />
              <TextFilter
                id="audit-target-type"
                name="target_type"
                label="Target type"
                defaultValue={adminFilters.targetType}
              />
              <TextFilter
                id="audit-target-id"
                name="target_id"
                label="Target ID"
                defaultValue={adminFilters.targetId}
              />
              <TextFilter
                id="audit-actor-principal"
                name="actor_principal_id"
                label="Actor principal ID"
                defaultValue={adminFilters.actorPrincipalId}
                placeholder="UUID"
              />
              <TextFilter
                id="audit-actor-key"
                name="actor_key_id"
                label="Actor key ID"
                defaultValue={adminFilters.actorKeyId}
                placeholder="UUID"
              />
              <TextFilter
                id="audit-reported-actor"
                name="reported_actor"
                label="Reported actor"
                defaultValue={adminFilters.reportedActor}
              />
              <TextFilter
                id="audit-limit"
                name="limit"
                type="number"
                label="Rows per page"
                defaultValue={String(adminFilters.limit)}
              />
            </div>
            <FilterActions clearHref="/audit?view=admin" />
          </form>

          {adminResult ? (
            adminResult.ok ? (
              <Section
                title="Admin audit"
                description="Admin credential and reported actor changes. Before/after values are sanitised and limited to approved fields."
              >
                {adminResult.data.items.length === 0 ? (
                  <EmptyState>No admin audit records match these filters.</EmptyState>
                ) : (
                  <TableWrap label="Admin audit">
                    <TableHead>
                      <Th>ID</Th>
                      <Th>Created</Th>
                      <Th>Action</Th>
                      <Th>Target type</Th>
                      <Th>Target ID</Th>
                      <Th>Tenant ID</Th>
                      <Th>Actor principal ID</Th>
                      <Th>Actor key ID</Th>
                      <Th>Reported actor</Th>
                      <Th>Before</Th>
                      <Th>After</Th>
                    </TableHead>
                    <tbody>
                      {adminResult.data.items.map((item) => (
                        <tr key={item.id} className="border-t">
                          <Td className="tabular-nums">{item.id}</Td>
                          <Td>{item.created_at}</Td>
                          <Td>{item.action}</Td>
                          <Td>{item.target_type}</Td>
                          <Td><IdValue value={item.target_id} /></Td>
                          <Td><IdValue value={item.tenant_id} /></Td>
                          <Td><IdValue value={item.actor_principal_id} /></Td>
                          <Td><IdValue value={item.actor_key_id} /></Td>
                          <Td><IdValue value={item.reported_actor} /></Td>
                          <Td><AuditValue value={item.before} /></Td>
                          <Td><AuditValue value={item.after} /></Td>
                        </tr>
                      ))}
                    </tbody>
                  </TableWrap>
                )}
                <Pagination
                  firstHref={auditHref("admin", adminFilters, { cursor: undefined })}
                  nextHref={
                    adminResult.data.next_cursor !== null
                      ? auditHref("admin", adminFilters, {
                          cursor: adminResult.data.next_cursor,
                        })
                      : null
                  }
                  hasCursor={adminFilters.cursor !== undefined}
                />
              </Section>
            ) : (
              <ReportError
                title="Could not load admin audit"
                message={adminResult.error}
                retryHref={retryHref}
              />
            )
          ) : null}
        </>
      ) : (
        <>
          <form method="get" action="/audit" className="space-y-3 rounded-xl border p-3">
            <input type="hidden" name="view" value="model" />
            <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
              <TextFilter
                id="model-audit-after"
                name="after"
                label="After (RFC 3339)"
                defaultValue={modelFilters.from}
                placeholder="2026-03-01T00:00:00Z"
              />
              <TextFilter
                id="model-audit-before"
                name="before"
                label="Before (RFC 3339)"
                defaultValue={modelFilters.to}
                placeholder="2026-04-01T00:00:00Z"
              />
              <TextFilter
                id="model-audit-tenant"
                name="tenant_id"
                label="Tenant ID"
                defaultValue={modelFilters.tenantId}
                placeholder="UUID"
              />
              <TextFilter
                id="model-audit-app"
                name="app_id"
                label="App ID"
                defaultValue={modelFilters.appId}
                placeholder="UUID"
              />
              <TextFilter
                id="model-audit-session"
                name="session_id"
                label="Session ID"
                defaultValue={modelFilters.sessionId}
                placeholder="UUID"
              />
              <TextFilter
                id="model-audit-job"
                name="job_id"
                label="Job ID"
                defaultValue={modelFilters.jobId}
                placeholder="UUID"
              />
              <TextFilter
                id="model-audit-model"
                name="model"
                label="Model"
                defaultValue={modelFilters.model}
                placeholder="model id"
              />
              <TextFilter
                id="model-audit-checksum"
                name="checksum"
                label="Checksum"
                defaultValue={modelFilters.checksum}
              />
              <TextFilter
                id="model-audit-purpose"
                name="purpose"
                label="Purpose"
                defaultValue={modelFilters.purpose}
                placeholder="asr, shadow..."
              />
              <FilterField htmlFor="model-audit-override" label="Compliance override">
                <NativeSelect
                  id="model-audit-override"
                  name="override"
                  defaultValue={modelFilters.override}
                >
                  <option value="">Any</option>
                  <option value="true">Overridden</option>
                  <option value="false">Not overridden</option>
                </NativeSelect>
              </FilterField>
              <TextFilter
                id="model-audit-limit"
                name="limit"
                type="number"
                label="Rows per page"
                defaultValue={String(modelFilters.limit)}
              />
            </div>
            <FilterActions clearHref="/audit?view=model" />
          </form>

          {modelResult ? (
            modelResult.ok ? (
              <Section
                title="Model audit"
                description="Model usage records per session or job with compliance flags and safe parameters. Hashes and IDs only."
              >
                {modelResult.data.items.length === 0 ? (
                  <EmptyState>No model audit records match these filters.</EmptyState>
                ) : (
                  <TableWrap label="Model audit">
                    <TableHead>
                      <Th>Seq</Th>
                      <Th>Created</Th>
                      <Th>Purpose</Th>
                      <Th>Model</Th>
                      <Th>Version</Th>
                      <Th>Checksum</Th>
                      <Th>Tenant ID</Th>
                      <Th>App ID</Th>
                      <Th>Session ID</Th>
                      <Th>Job ID</Th>
                      <Th>Compliance</Th>
                      <Th>Parameters</Th>
                      <Th>Record hash</Th>
                    </TableHead>
                    <tbody>
                      {modelResult.data.items.map((item) => (
                        <tr key={item.id} className="border-t">
                          <Td className="tabular-nums">{item.seq}</Td>
                          <Td>{item.created_at}</Td>
                          <Td>{item.purpose}</Td>
                          <Td>{item.model_id}</Td>
                          <Td>{item.model_version}</Td>
                          <Td><IdValue value={item.checksum} /></Td>
                          <Td><IdValue value={item.tenant_id} /></Td>
                          <Td><IdValue value={item.app_id} /></Td>
                          <Td><IdValue value={item.session_id} /></Td>
                          <Td><IdValue value={item.job_id} /></Td>
                          <Td>
                            {item.compliance.level}
                            {item.compliance.zero_retention ? " · zero retention" : ""}
                            {item.compliance.allow_foreign_residency
                              ? " · foreign residency allowed"
                              : ""}
                            {item.compliance.overridden ? " · overridden" : ""}
                          </Td>
                          <Td>
                            <AuditValue value={visibleModelAuditParameters(item.parameters)} />
                          </Td>
                          <Td><IdValue value={item.record_hash} /></Td>
                        </tr>
                      ))}
                    </tbody>
                  </TableWrap>
                )}
                <Pagination
                  firstHref={auditHref("model", modelFilters, { cursor: undefined })}
                  nextHref={
                    modelResult.data.next_cursor !== null
                      ? auditHref("model", modelFilters, {
                          cursor: modelResult.data.next_cursor,
                        })
                      : null
                  }
                  hasCursor={modelFilters.cursor !== undefined}
                />
              </Section>
            ) : (
              <ReportError
                title="Could not load model audit"
                message={modelResult.error}
                retryHref={retryHref}
              />
            )
          ) : null}
        </>
      )}
    </div>
  );
}
