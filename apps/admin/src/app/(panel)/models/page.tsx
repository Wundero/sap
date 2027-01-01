import Link from "next/link";
import { Badge } from "@sam-audio/ui";
import {
  canWriteSettings,
  modelsHref,
  parseModelFilters,
} from "@/lib/operations";
import { formatNumber, formatSeconds, readParam, type SearchParams } from "@/lib/reporting";
import { createPanelAdminClient } from "@/lib/server/admin-client";
import { requirePageSession } from "@/lib/server/page-session";
import { loadReport } from "@/lib/server/reporting";
import {
  promoteModelAction,
  rollbackModelAction,
} from "@/lib/server/actions/operations";
import { MutationForm } from "@/components/mutation-form";
import {
  PageNotice,
  ReadOnlyNote,
  TextArea,
} from "@/components/operation-ui";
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

export default async function ModelsPage({
  searchParams,
}: {
  searchParams: Promise<SearchParams>;
}) {
  const session = await requirePageSession();
  const params = await searchParams;
  const filters = parseModelFilters(params);
  const notice = readParam(params, "notice");
  const error = readParam(params, "error");
  const canWrite = canWriteSettings(session.role);
  const client = createPanelAdminClient(session);
  const returnHref = modelsHref(filters);

  const evalQuery = {
    model_id: filters.modelId || undefined,
    model_version: filters.modelVersion || undefined,
    after: filters.after || undefined,
    before: filters.before || undefined,
    cursor: filters.evalCursor || undefined,
    limit: filters.limit,
  };
  const shadowQuery = {
    model_id: filters.modelId || undefined,
    model_version: filters.modelVersion || undefined,
    outcome: filters.outcome
      ? (filters.outcome as "succeeded" | "failed")
      : undefined,
    after: filters.after || undefined,
    before: filters.before || undefined,
    cursor: filters.shadowCursor || undefined,
    limit: filters.limit,
  };

  const [models, evaluations, shadows, selectedModel, selectedVersions] =
    await Promise.all([
      loadReport(() =>
        client.listAdminModels({
          query: {
            limit: 100,
            cursor: filters.cursor || undefined,
          },
        }),
      ),
      loadReport(() => client.listAdminModelEvaluations({ query: evalQuery })),
      loadReport(() => client.listAdminModelShadows({ query: shadowQuery })),
      filters.modelId
        ? loadReport(() =>
            client.getAdminModel({ path: { model_id: filters.modelId } }),
          )
        : Promise.resolve(null),
      filters.modelId
        ? loadReport(() =>
            client.listAdminModelVersions({
              path: { model_id: filters.modelId },
            }),
          )
        : Promise.resolve(null),
    ]);

  return (
    <div className="space-y-6">
      <PageHeader
        title="Models"
        description="Configured and stored model versions, evaluation gate results, shadow results, and gated promotion or rollback. New model bindings require a passing evaluation gate; promotion and rollback are audited with before/after state."
      />
      <PageNotice notice={notice} error={error} />
      {!canWrite ? (
        <ReadOnlyNote>
          Your role can view models, versions, evaluation results and shadow
          results, but promote/rollback need the operator or owner role.
        </ReadOnlyNote>
      ) : null}

      <form
        method="get"
        action="/models"
        className="grid gap-3 rounded-xl border p-3 sm:grid-cols-2 lg:grid-cols-5"
      >
        <TextFilter
          id="models-model"
          name="model_id"
          label="Model ID"
          defaultValue={filters.modelId}
          placeholder="whisper-large"
        />
        <TextFilter
          id="models-version"
          name="model_version"
          label="Model version"
          defaultValue={filters.modelVersion}
          placeholder="v3"
        />
        <FilterField htmlFor="models-outcome" label="Shadow outcome">
          <NativeSelect id="models-outcome" name="outcome" defaultValue={filters.outcome}>
            <option value="">All outcomes</option>
            <option value="succeeded">succeeded</option>
            <option value="failed">failed</option>
          </NativeSelect>
        </FilterField>
        <TextFilter
          id="models-after"
          name="after"
          label="After (RFC 3339)"
          defaultValue={filters.after}
          placeholder="2026-03-01T00:00:00Z"
        />
        <TextFilter
          id="models-before"
          name="before"
          label="Before (RFC 3339)"
          defaultValue={filters.before}
          placeholder="2026-04-01T00:00:00Z"
        />
        <div className="flex items-end">
          <FilterActions clearHref="/models" />
        </div>
      </form>

      <Section
        title="Models and active versions"
        description="Model and version IDs plus public manifest metadata. App names and tenant content are never shown."
      >
        {!models.ok ? (
          <ReportError
            title="Could not load models"
            message={models.error}
            retryHref={returnHref}
          />
        ) : models.data.models.length === 0 ? (
          <EmptyState>No configured or stored models.</EmptyState>
        ) : (
          <TableWrap label="Models">
            <TableHead>
              <Th>Model ID</Th>
              <Th>Active version</Th>
              <Th>Active checksum</Th>
              <Th>Stored versions</Th>
              <Th>Backend</Th>
              <Th>Licence / commercial</Th>
              <Th>Compliance</Th>
              <Th>Details</Th>
            </TableHead>
            <tbody>
              {models.data.models.map((model) => (
                <tr key={model.model_id} className="border-t align-top">
                  <Td>
                    <code className="text-[11px]">{model.model_id}</code>
                  </Td>
                  <Td>{model.active_version ?? "—"}</Td>
                  <Td>
                    <IdValue value={model.active_checksum} />
                  </Td>
                  <Td className="tabular-nums">{formatNumber(model.versions, 0)}</Td>
                  <Td>{model.backend ?? "—"}</Td>
                  <Td>
                    {[model.spdx, model.commercial_use].filter(Boolean).join(" · ") || "—"}
                  </Td>
                  <Td>{model.compliance_level ?? "—"}</Td>
                  <Td>
                    <Link
                      href={modelsHref(filters, {
                        modelId: model.model_id,
                        evalCursor: "",
                        shadowCursor: "",
                        cursor: "",
                      })}
                      className="font-medium text-primary underline-offset-4 hover:underline"
                    >
                      Versions & actions
                    </Link>
                  </Td>
                </tr>
              ))}
            </tbody>
          </TableWrap>
        )}
        {models.ok ? (
          <Pagination
            firstHref={modelsHref(filters, { cursor: "" })}
            nextHref={
              models.data.next_cursor
                ? modelsHref(filters, { cursor: models.data.next_cursor })
                : null
            }
            hasCursor={Boolean(filters.cursor)}
          />
        ) : null}
      </Section>

      {filters.modelId ? (
        <Section
          title={`Selected model: ${filters.modelId}`}
          description="Versions and lifecycle controls are scoped to this model. The promotion form sends the inline manifest through the gated admin API."
        >
          {!selectedModel || !selectedVersions ? null : !selectedModel.ok ? (
            <ReportError
              title="Could not load selected model"
              message={selectedModel.error}
              retryHref={returnHref}
            />
          ) : !selectedVersions.ok ? (
            <ReportError
              title="Could not load model versions"
              message={selectedVersions.error}
              retryHref={returnHref}
            />
          ) : (
            <div className="space-y-4">
              <div className="flex flex-wrap items-center gap-2 text-xs">
                <Badge variant="outline">
                  Active {selectedModel.data.active_version ?? "none"}
                </Badge>
                <Badge variant="outline">
                  Backend {selectedModel.data.backend ?? "unknown"}
                </Badge>
                <Badge variant="outline">
                  Compliance {selectedModel.data.compliance_level ?? "unknown"}
                </Badge>
              </div>
              {selectedVersions.data.versions.length === 0 ? (
                <EmptyState>No stored versions for this model yet.</EmptyState>
              ) : (
                <TableWrap label="Model versions">
                  <TableHead>
                    <Th>Version</Th>
                    <Th>Checksum</Th>
                    <Th>State</Th>
                    <Th>Activated</Th>
                    <Th>Retired</Th>
                  </TableHead>
                  <tbody>
                    {selectedVersions.data.versions.map((version) => (
                      <tr key={`${version.model_version}-${version.checksum}`} className="border-t">
                        <Td>{version.model_version}</Td>
                        <Td>
                          <IdValue value={version.checksum} />
                        </Td>
                        <Td>
                          <Badge variant={version.active ? "secondary" : "outline"}>
                            {version.active ? "active" : "retired"}
                          </Badge>
                        </Td>
                        <Td>{version.activated_at}</Td>
                        <Td>{version.retired_at ?? "—"}</Td>
                      </tr>
                    ))}
                  </tbody>
                </TableWrap>
              )}
              {canWrite ? (
                <div className="grid gap-4 lg:grid-cols-2">
                  <div className="space-y-2 rounded-lg border p-3">
                    <h3 className="text-sm font-semibold">Promote model version</h3>
                    <MutationForm
                      action={promoteModelAction}
                      submitLabel="Promote manifest"
                      danger
                      confirmEffect="Validates the inline manifest against pipeline, licence and compliance policy, requires the latest evaluation gate for the exact model/version/checksum to have passed, rewrites the active manifest and model_versions row, and retires the current active version."
                      hidden={{
                        return_to: returnHref,
                        model_id: selectedModel.data.model_id,
                      }}
                    >
                      <TextArea
                        id="model-promote-manifest"
                        name="manifest"
                        label="Model manifest TOML"
                        rows={8}
                        placeholder={'id = "whisper-large"\nversion = "v4"\n...'}
                        hint="The manifest id must match the selected model. Promotion fails closed when the evaluation gate has not passed."
                      />
                    </MutationForm>
                  </div>
                  <div className="space-y-2 rounded-lg border p-3">
                    <h3 className="text-sm font-semibold">Roll back model</h3>
                    <MutationForm
                      action={rollbackModelAction}
                      submitLabel="Roll back to retired version"
                      danger
                      confirmEffect="Rolls this model back to its most recently retired version and retires the active version through the audited lifecycle API. Fails if there is no retired version."
                      hidden={{
                        return_to: returnHref,
                        model_id: selectedModel.data.model_id,
                      }}
                    />
                  </div>
                </div>
              ) : (
                <p className="text-xs text-muted-foreground">
                  Promote and rollback controls are hidden for your read-only role.
                </p>
              )}
            </div>
          )}
        </Section>
      ) : null}

      <Section
        title="Evaluation gate results"
        description="Sanitized gate outcomes. Missing items or failed metrics mark an incomplete result; promotion still requires passed=true for the exact model, version and checksum."
      >
        {!evaluations.ok ? (
          <ReportError
            title="Could not load evaluation results"
            message={evaluations.error}
            retryHref={returnHref}
          />
        ) : evaluations.data.evaluations.length === 0 ? (
          <EmptyState>No model evaluation records match these filters.</EmptyState>
        ) : (
          <TableWrap label="Model evaluation results">
            <TableHead>
              <Th>Model / version</Th>
              <Th>Checksum</Th>
              <Th>Gate</Th>
              <Th>Golden</Th>
              <Th>Candidate / current</Th>
              <Th>Metrics</Th>
              <Th>Created</Th>
            </TableHead>
            <tbody>
              {evaluations.data.evaluations.map((evaluation) => (
                <tr key={evaluation.id} className="border-t align-top">
                  <Td>
                    <code className="text-[11px]">{evaluation.model_id}</code> @{" "}
                    {evaluation.model_version}
                    <div className="text-[11px] text-muted-foreground">
                      split {evaluation.split} · golden {evaluation.golden_version} (
                      {evaluation.golden_commit})
                    </div>
                  </Td>
                  <Td>
                    <IdValue value={evaluation.checksum} />
                  </Td>
                  <Td>
                    <div className="space-y-1">
                      <Badge variant={evaluation.passed ? "secondary" : "destructive"}>
                        {evaluation.passed ? "passed" : "failed"}
                      </Badge>
                      {evaluation.missing_items > 0 ? (
                        <Badge variant="outline">
                          Incomplete: {evaluation.missing_items} missing
                        </Badge>
                      ) : null}
                      {evaluation.failed_metrics > 0 ? (
                        <Badge variant="destructive">
                          {evaluation.failed_metrics} failed metrics
                        </Badge>
                      ) : null}
                    </div>
                  </Td>
                  <Td>
                    {evaluation.candidate_system} / {evaluation.current_system}
                  </Td>
                  <Td className="text-xs">
                    <details>
                      <summary className="cursor-pointer">
                        {evaluation.metrics.length} metrics
                      </summary>
                      <ul className="mt-1 space-y-1">
                        {evaluation.metrics.map((metric) => (
                          <li key={metric.slot}>
                            {metric.slot}: {metric.candidate ?? "—"} vs{" "}
                            {metric.current ?? "—"}{" "}
                            <Badge variant={metric.passed ? "outline" : "destructive"}>
                              {metric.passed ? "pass" : "fail"}
                            </Badge>
                          </li>
                        ))}
                      </ul>
                    </details>
                  </Td>
                  <Td>{evaluation.created_at}</Td>
                </tr>
              ))}
            </tbody>
          </TableWrap>
        )}
        {evaluations.ok ? (
          <Pagination
            firstHref={modelsHref(filters, { evalCursor: "" })}
            nextHref={
              evaluations.data.next_cursor
                ? modelsHref(filters, { evalCursor: evaluations.data.next_cursor })
                : null
            }
            hasCursor={Boolean(filters.evalCursor)}
          />
        ) : null}
      </Section>

      <Section
        title="Shadow model results"
        description="Safe shadow outcomes, latency and utterance counts with IDs only; no transcripts or raw error text."
      >
        {!shadows.ok ? (
          <ReportError
            title="Could not load shadow results"
            message={shadows.error}
            retryHref={returnHref}
          />
        ) : shadows.data.results.length === 0 ? (
          <EmptyState>No shadow results match these filters.</EmptyState>
        ) : (
          <TableWrap label="Model shadow results">
            <TableHead>
              <Th>Model / version</Th>
              <Th>Checksum</Th>
              <Th>Outcome</Th>
              <Th>Error code</Th>
              <Th>Latency</Th>
              <Th>Utterances</Th>
              <Th>Session / job IDs</Th>
              <Th>Created</Th>
            </TableHead>
            <tbody>
              {shadows.data.results.map((shadow) => (
                <tr key={shadow.id} className="border-t align-top">
                  <Td>
                    <code className="text-[11px]">{shadow.model_id}</code> @{" "}
                    {shadow.model_version}
                  </Td>
                  <Td>
                    <IdValue value={shadow.checksum} />
                  </Td>
                  <Td>
                    <Badge variant={shadow.outcome === "succeeded" ? "secondary" : "destructive"}>
                      {shadow.outcome}
                    </Badge>
                  </Td>
                  <Td>{shadow.error_code ?? "—"}</Td>
                  <Td>{formatSeconds(shadow.latency_ms / 1000)}</Td>
                  <Td className="tabular-nums">
                    {shadow.utterances === null ? "—" : formatNumber(shadow.utterances, 0)}
                  </Td>
                  <Td>
                    {[shadow.session_id, shadow.job_id]
                      .filter(Boolean)
                      .map((id) => <IdValue key={id} value={id} />)}
                  </Td>
                  <Td>{shadow.created_at}</Td>
                </tr>
              ))}
            </tbody>
          </TableWrap>
        )}
        {shadows.ok ? (
          <Pagination
            firstHref={modelsHref(filters, { shadowCursor: "" })}
            nextHref={
              shadows.data.next_cursor
                ? modelsHref(filters, { shadowCursor: shadows.data.next_cursor })
                : null
            }
            hasCursor={Boolean(filters.shadowCursor)}
          />
        ) : null}
      </Section>
    </div>
  );
}
