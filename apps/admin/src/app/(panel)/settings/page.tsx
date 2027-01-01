import Link from "next/link";
import { Badge, Input, Label } from "@sam-audio/ui";
import {
  SETTING_DESCRIPTIONS,
  canWriteSettings,
  formatSettingInput,
  isLockedSetting,
  settingInputKind,
  settingsHref,
} from "@/lib/operations";
import { formatNumber, readParam, type SearchParams } from "@/lib/reporting";
import { createPanelAdminClient } from "@/lib/server/admin-client";
import { requirePageSession } from "@/lib/server/page-session";
import { loadReport } from "@/lib/server/reporting";
import {
  restoreSettingsAction,
  settingsAction,
} from "@/lib/server/actions/operations";
import { MutationForm } from "@/components/mutation-form";
import { SettingsForm } from "@/components/settings-form";
import {
  PageNotice,
  ReadOnlyNote,
  TextArea,
} from "@/components/operation-ui";
import {
  EmptyState,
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

function settingFieldId(key: string): string {
  return `settings-${key.replace(/[^a-zA-Z0-9]+/g, "-")}`;
}

export default async function SettingsPage({
  searchParams,
}: {
  searchParams: Promise<SearchParams>;
}) {
  const session = await requirePageSession();
  const params = await searchParams;
  const notice = readParam(params, "notice");
  const error = readParam(params, "error");
  const versionRaw = readParam(params, "version");
  const version = /^\d+$/.test(versionRaw) ? Number(versionRaw) : undefined;
  const beforeRaw = readParam(params, "before");
  const before = /^\d+$/.test(beforeRaw) ? Number(beforeRaw) : undefined;
  const canWrite = canWriteSettings(session.role);
  const client = createPanelAdminClient(session);
  const retryHref = settingsHref({
    version: versionRaw || undefined,
    before: beforeRaw || undefined,
  });

  const [current, status, history, selectedVersion] = await Promise.all([
    loadReport(() => client.getSettings()),
    loadReport(() => client.getSettingsStatus()),
    loadReport(() =>
      client.listSettingsHistory({
        query: { limit: 20, ...(before !== undefined ? { before } : {}) },
      }),
    ),
    version !== undefined
      ? loadReport(() =>
          client.getSettingsVersion({ path: { version } }),
        )
      : Promise.resolve(null),
  ]);

  const settingsObject =
    current.ok &&
    current.data.settings &&
    typeof current.data.settings === "object" &&
    !Array.isArray(current.data.settings)
      ? (current.data.settings as Record<string, unknown>)
      : {};
  const settingKeys = Object.keys(settingsObject).sort((a, b) => a.localeCompare(b));
  const locked = current.ok ? current.data.locked : [];

  return (
    <div className="space-y-6">
      <PageHeader
        title="Settings"
        description="Edit runtime pipeline, ROVER weights and thresholds; compare and preview changes; apply with version-conflict protection; and view or restore immutable history. Deployment-locked keys are read-only and always win."
      />
      <PageNotice notice={notice} error={error} />
      {!canWrite ? (
        <ReadOnlyNote>
          Your role can view runtime settings, node status and history, but
          editing, previewing, applying and restoring need the operator or owner
          role. Changes that loosen compliance or shorten audit retention need
          the owner role.
        </ReadOnlyNote>
      ) : null}

      {!current.ok ? (
        <ReportError
          title="Could not load runtime settings"
          message={current.error}
          retryHref={retryHref}
        />
      ) : (
        <>
          <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
            <StatCard
              label="Current version"
              value={formatNumber(current.data.version, 0)}
              detail="Version 0 is the TOML base document"
            />
            <StatCard
              label="Applied version"
              value={
                status.ok ? formatNumber(status.data.applied_version, 0) : "—"
              }
              detail="Nodes apply within ~10 seconds"
            />
            <StatCard
              label="Locked paths"
              value={formatNumber(locked.length, 0)}
              detail={locked.length > 0 ? locked.join(", ") : "No deployment locks"}
            />
            <StatCard
              label="Node alerts"
              value={status.ok ? formatNumber(status.data.alerts.length, 0) : "—"}
              detail="Apply failures keep the last good version"
            />
          </div>

          <Section
            title="Edit current settings"
            description={
              canWrite
                ? "Edit values below, compare/preview, then apply with a reason. JSON fields hold pipeline model slots including ROVER weights and structured thresholds; deployment-locked fields are disabled."
                : "Current effective settings are shown read-only. Locked fields are disabled."
            }
          >
            <SettingsForm
              key={current.data.version}
              action={settingsAction}
              hidden={{
                expected_version: String(current.data.version),
                return_to: retryHref,
              }}
              disabled={!canWrite}
              disabledNote="Read-only: your panel role cannot edit runtime settings."
              confirmEffect="Saves a new immutable settings version and applies it to nodes within ~10 seconds. Running sessions keep their captured snapshot; new sessions and jobs use the new version. Locked keys are unchanged; version conflicts are rejected."
            >
              {settingKeys.length === 0 ? (
                <EmptyState>No runtime settings were returned.</EmptyState>
              ) : (
                <div className="grid gap-3 lg:grid-cols-2">
                  {settingKeys.map((key) => {
                    const value = settingsObject[key];
                    const kind = settingInputKind(value);
                    const lockedField = isLockedSetting(locked, key);
                    const id = settingFieldId(key);
                    const fieldName = `setting:${key}`;
                    const textValue = formatSettingInput(value, kind);
                    return (
                      <div key={key} className="space-y-1 rounded-lg border p-3">
                        <div className="flex flex-wrap items-center justify-between gap-2">
                          <Label htmlFor={id} className="font-mono text-xs">
                            {key}
                          </Label>
                          {lockedField ? (
                            <Badge variant="outline">Locked by deployment file</Badge>
                          ) : null}
                        </div>
                        <p className="text-xs text-muted-foreground">
                          {SETTING_DESCRIPTIONS[key] ?? "Runtime setting"}
                        </p>
                        <input type="hidden" name={`kind:${key}`} value={kind} />
                        {kind === "json" ? (
                          <TextArea
                            id={id}
                            name={fieldName}
                            label={`${key} (JSON)`}
                            defaultValue={textValue}
                            rows={key.startsWith("pipeline.") ? 8 : 4}
                            disabled={lockedField || !canWrite}
                          />
                        ) : kind === "boolean" ? (
                          <NativeSelect
                            id={id}
                            name={fieldName}
                            defaultValue={String(value)}
                            disabled={lockedField || !canWrite}
                          >
                            <option value="true">true</option>
                            <option value="false">false</option>
                          </NativeSelect>
                        ) : (
                          <Input
                            id={id}
                            name={fieldName}
                            type={kind === "number" ? "number" : "text"}
                            step={kind === "number" ? "any" : undefined}
                            defaultValue={textValue}
                            disabled={lockedField || !canWrite}
                          />
                        )}
                      </div>
                    );
                  })}
                </div>
              )}
              <div className="max-w-md">
                <TextFilter
                  id="settings-reason"
                  name="reason"
                  label="Reason (required to apply)"
                  placeholder="e.g. tune ROVER weight from corpus calibration"
                />
              </div>
            </SettingsForm>
          </Section>
        </>
      )}

      <Section
        title="Node status and apply alerts"
        description="Nodes keep their last good version when an apply fails. This section reports propagation and alerts from the settings API."
      >
        {!status.ok ? (
          <ReportError
            title="Could not load settings status"
            message={status.error}
            retryHref={retryHref}
          />
        ) : (
          <div className="space-y-4">
            {status.data.nodes.length === 0 ? (
              <EmptyState>No nodes have reported settings status yet.</EmptyState>
            ) : (
              <TableWrap label="Settings node status">
                <TableHead>
                  <Th>Node</Th>
                  <Th>Role</Th>
                  <Th>Applied version</Th>
                  <Th>Last good</Th>
                  <Th>Last error</Th>
                  <Th>Reported</Th>
                </TableHead>
                <tbody>
                  {status.data.nodes.map((node) => (
                    <tr key={node.node_id} className="border-t align-top">
                      <Td>
                        <code className="text-[11px]">{node.node_id}</code>
                      </Td>
                      <Td>{node.role}</Td>
                      <Td className="tabular-nums">
                        {formatNumber(node.applied_version, 0)}
                      </Td>
                      <Td className="tabular-nums">
                        {formatNumber(node.last_good_version, 0)}
                      </Td>
                      <Td>{node.last_error ?? "—"}</Td>
                      <Td>{node.reported_at}</Td>
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
            {status.data.alerts.length === 0 ? null : (
              <div className="space-y-2">
                <h3 className="text-sm font-semibold">Recent apply alerts</h3>
                <TableWrap label="Settings apply alerts">
                  <TableHead>
                    <Th>Node</Th>
                    <Th>Attempted</Th>
                    <Th>Last good</Th>
                    <Th>Error</Th>
                    <Th>Created</Th>
                  </TableHead>
                  <tbody>
                    {status.data.alerts.map((alert) => (
                      <tr key={alert.id} className="border-t align-top">
                        <Td>
                          <code className="text-[11px]">{alert.node_id}</code>
                        </Td>
                        <Td className="tabular-nums">
                          {formatNumber(alert.attempted_version, 0)}
                        </Td>
                        <Td className="tabular-nums">
                          {formatNumber(alert.last_good_version, 0)}
                        </Td>
                        <Td>{alert.error}</Td>
                        <Td>{alert.created_at}</Td>
                      </tr>
                    ))}
                  </tbody>
                </TableWrap>
              </div>
            )}
          </div>
        )}
      </Section>

      {version !== undefined ? (
        <Section
          title={`Version ${version} detail`}
          description="Historical version content and restore control. Restoring creates a new version; deployment locks still apply."
        >
          {!selectedVersion ? null : !selectedVersion.ok ? (
            <ReportError
              title="Could not load settings version"
              message={selectedVersion.error}
              retryHref={retryHref}
            />
          ) : (
            <div className="space-y-4">
              <div className="flex flex-wrap items-center gap-2 text-xs">
                <Badge variant="secondary">
                  Version {selectedVersion.data.version}
                </Badge>
                <span>Author: {selectedVersion.data.author}</span>
                <span>Created: {selectedVersion.data.created_at}</span>
                {selectedVersion.data.restored_from !== null ? (
                  <Badge variant="outline">
                    Restored from {selectedVersion.data.restored_from}
                  </Badge>
                ) : null}
                <span>Reason: {selectedVersion.data.reason}</span>
              </div>
              <div className="grid gap-3 lg:grid-cols-2">
                <div className="space-y-1">
                  <h3 className="text-sm font-semibold">Before</h3>
                  <pre className="max-h-80 overflow-auto rounded-lg border bg-muted/40 p-2 text-[11px] whitespace-pre-wrap">
                    {JSON.stringify(selectedVersion.data.before, null, 2)}
                  </pre>
                </div>
                <div className="space-y-1">
                  <h3 className="text-sm font-semibold">After</h3>
                  <pre className="max-h-80 overflow-auto rounded-lg border bg-muted/40 p-2 text-[11px] whitespace-pre-wrap">
                    {JSON.stringify(selectedVersion.data.after, null, 2)}
                  </pre>
                </div>
              </div>
              {canWrite && current.ok ? (
                <MutationForm
                  action={restoreSettingsAction}
                  submitLabel={`Restore version ${selectedVersion.data.version}`}
                  danger
                  confirmEffect={`Restores version ${selectedVersion.data.version} as a new immutable settings version. Current deployment locks still win and dangerous changes (loosening compliance or shortening audit retention) need full owner permission and a reason.`}
                  hidden={{
                    version: String(selectedVersion.data.version),
                    expected_version: String(current.data.version),
                    return_to: settingsHref({
                      before: beforeRaw || undefined,
                    }),
                  }}
                >
                  <TextFilter
                    id="settings-restore-reason"
                    name="reason"
                    label="Restore reason"
                    placeholder="Why restore this version?"
                  />
                </MutationForm>
              ) : (
                <p className="text-xs text-muted-foreground">
                  Restore is hidden for your read-only role.
                </p>
              )}
            </div>
          )}
        </Section>
      ) : null}

      <Section
        title="Version history"
        description="Immutable settings versions, newest first. Select a version to compare its before/after documents or restore it."
      >
        {!history.ok ? (
          <ReportError
            title="Could not load settings history"
            message={history.error}
            retryHref={retryHref}
          />
        ) : history.data.versions.length === 0 ? (
          <EmptyState>No settings versions recorded yet.</EmptyState>
        ) : (
          <TableWrap label="Settings history">
            <TableHead>
              <Th>Version</Th>
              <Th>Created</Th>
              <Th>Author</Th>
              <Th>Reason</Th>
              <Th>Restored from</Th>
              <Th>Detail</Th>
            </TableHead>
            <tbody>
              {history.data.versions.map((entry) => (
                <tr key={entry.version} className="border-t align-top">
                  <Td className="tabular-nums">{formatNumber(entry.version, 0)}</Td>
                  <Td>{entry.created_at}</Td>
                  <Td>{entry.author}</Td>
                  <Td>{entry.reason}</Td>
                  <Td>{entry.restored_from ?? "—"}</Td>
                  <Td>
                    <Link
                      href={settingsHref({
                        version: String(entry.version),
                        before: beforeRaw || undefined,
                      })}
                      className="font-medium text-primary underline-offset-4 hover:underline"
                    >
                      View / restore
                    </Link>
                  </Td>
                </tr>
              ))}
            </tbody>
          </TableWrap>
        )}
        {history.ok && history.data.next_cursor !== null ? (
          <nav aria-label="History pagination" className="flex flex-wrap gap-2">
            {before !== undefined ? (
              <Link
                href={settingsHref({ version: versionRaw || undefined })}
                className="rounded-md border px-2.5 py-1.5 text-sm font-medium hover:bg-muted"
              >
                Newest versions
              </Link>
            ) : null}
            <Link
              href={settingsHref({
                before: String(history.data.next_cursor),
                version: versionRaw || undefined,
              })}
              className="rounded-md border px-2.5 py-1.5 text-sm font-medium hover:bg-muted"
            >
              Older versions
            </Link>
          </nav>
        ) : null}
      </Section>
    </div>
  );
}
