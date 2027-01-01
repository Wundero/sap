import type { components } from "@sam-audio/admin-sdk";
import { ROLE_SCOPES, type PanelRole } from "./roles";

export type SearchParams = Record<string, string | string[] | undefined>;
export type ReportIndicator = components["schemas"]["AdminReportIndicators"];

export const REPORT_GROUPS = [
  "tenant",
  "app",
  "user",
  "recording",
  "model",
  "machine",
  "resource_type",
] as const;
export type ReportGroup = (typeof REPORT_GROUPS)[number];

export const REPORT_STEPS = ["hour", "day", "month"] as const;
export type ReportStep = (typeof REPORT_STEPS)[number];

export const EXPORT_KINDS = ["usage", "costs", "overhead", "machines"] as const;
export type ExportKind = (typeof EXPORT_KINDS)[number];

export const EXPORT_OPERATIONS: Record<
  ExportKind,
  "listAdminUsage" | "listAdminCosts" | "listAdminOverheadCosts" | "listAdminMachineCosts"
> = {
  usage: "listAdminUsage",
  costs: "listAdminCosts",
  overhead: "listAdminOverheadCosts",
  machines: "listAdminMachineCosts",
};

const REPORT_SCOPE_BY_KIND: Record<"reports" | "audit" | "export", readonly string[]> = {
  reports: ["read_only", "billing", "full"],
  audit: ["read_only", "billing", "full"],
  export: ["read_only", "billing", "full"],
};

/** Whether a panel role may use a reporting capability; the SAP API still enforces scopes. */
export function canUseReporting(
  role: PanelRole,
  capability: "reports" | "audit" | "export" = "reports",
): boolean {
  const allowed = REPORT_SCOPE_BY_KIND[capability];
  return ROLE_SCOPES[role].some((scope) => allowed.includes(scope));
}

export function canAccessExport(role: PanelRole, kind: ExportKind): boolean {
  return EXPORT_KINDS.includes(kind) && canUseReporting(role, "export");
}

export function isExportKind(value: string): value is ExportKind {
  return (EXPORT_KINDS as readonly string[]).includes(value);
}

function rawValues(params: SearchParams, name: string): string[] {
  const value = params[name];
  if (value === undefined) return [];
  return Array.isArray(value) ? value : [value];
}

export function readParam(params: SearchParams, name: string): string {
  return (rawValues(params, name)[0] ?? "").trim().slice(0, 512);
}

export function readListParam(params: SearchParams, name: string): string[] {
  const values: string[] = [];
  for (const raw of rawValues(params, name)) {
    for (const part of raw.split(",")) {
      const trimmed = part.trim().slice(0, 128);
      if (trimmed) values.push(trimmed);
    }
  }
  return values;
}

export function readIntParam(
  params: SearchParams,
  name: string,
  fallback: number,
  min: number,
  max: number,
): number {
  const parsed = Number.parseInt(readParam(params, name), 10);
  if (!Number.isFinite(parsed)) return fallback;
  return Math.min(max, Math.max(min, parsed));
}

export function parseReportGroups(params: SearchParams): ReportGroup[] {
  const requested = readListParam(params, "group_by");
  const chosen = new Set(requested);
  return REPORT_GROUPS.filter((group) => chosen.has(group));
}

export function parseStep(
  params: SearchParams,
  fallback: ReportStep | "" = "day",
): ReportStep | "" {
  const value = readParam(params, "step");
  if (value === "") return fallback;
  return (REPORT_STEPS as readonly string[]).includes(value)
    ? (value as ReportStep)
    : fallback;
}

export interface RangeFilters {
  from: string;
  to: string;
}

export function parseRangeFilters(params: SearchParams): RangeFilters {
  return {
    from: readParam(params, "from"),
    to: readParam(params, "to"),
  };
}

export interface UsageCostFilters extends RangeFilters {
  tenantId: string;
  appId: string;
  userId: string;
  recordingId: string;
  model: string;
  machine: string;
  resourceType: string;
  step: ReportStep;
  groups: ReportGroup[];
  limit: number;
}

export function parseUsageCostFilters(params: SearchParams): UsageCostFilters {
  const step = parseStep(params, "day");
  return {
    ...parseRangeFilters(params),
    tenantId: readParam(params, "tenant_id"),
    appId: readParam(params, "app_id"),
    userId: readParam(params, "user_id"),
    recordingId: readParam(params, "recording_id"),
    model: readParam(params, "model"),
    machine: readParam(params, "machine"),
    resourceType: readParam(params, "resource_type"),
    step: step === "" ? "day" : step,
    groups: parseReportGroups(params),
    limit: readIntParam(params, "limit", 100, 1, 500),
  };
}

export function usageCostQuery(
  filters: UsageCostFilters,
  cursor = "",
): Record<string, string | string[] | number | undefined> {
  return {
    from: filters.from || undefined,
    to: filters.to || undefined,
    tenant_id: filters.tenantId || undefined,
    app_id: filters.appId || undefined,
    user_id: filters.userId || undefined,
    recording_id: filters.recordingId || undefined,
    model: filters.model || undefined,
    machine: filters.machine || undefined,
    resource_type: filters.resourceType || undefined,
    group_by: filters.groups.length > 0 ? filters.groups : undefined,
    step: filters.step,
    limit: filters.limit,
    cursor: cursor || undefined,
  };
}

function appendIf(search: URLSearchParams, name: string, value: string): void {
  if (value.trim()) search.set(name, value.trim());
}

function appendGroups(search: URLSearchParams, groups: readonly ReportGroup[]): void {
  for (const group of groups) search.append("group_by", group);
}

function withQuery(path: string, search: URLSearchParams): string {
  const query = search.toString();
  return query ? `${path}?${query}` : path;
}

export function usageCostHref(
  view: "usage" | "costs",
  filters: UsageCostFilters,
  cursor = "",
): string {
  const search = new URLSearchParams();
  search.set("view", view);
  appendIf(search, "from", filters.from);
  appendIf(search, "to", filters.to);
  appendIf(search, "tenant_id", filters.tenantId);
  appendIf(search, "app_id", filters.appId);
  appendIf(search, "user_id", filters.userId);
  appendIf(search, "recording_id", filters.recordingId);
  appendIf(search, "model", filters.model);
  appendIf(search, "machine", filters.machine);
  appendIf(search, "resource_type", filters.resourceType);
  search.set("step", filters.step);
  appendGroups(search, filters.groups);
  if (filters.limit !== 100) search.set("limit", String(filters.limit));
  if (cursor) search.set("cursor", cursor);
  return withQuery("/usage", search);
}

export function csvHref(
  kind: ExportKind,
  filters: UsageCostFilters | RangeFilters | { from: string; to: string; tenantId?: string; machine?: string },
): string {
  const search = new URLSearchParams();
  appendIf(search, "from", filters.from);
  appendIf(search, "to", filters.to);
  if (kind === "usage" || kind === "costs") {
    const detail = filters as UsageCostFilters;
    appendIf(search, "tenant_id", detail.tenantId ?? "");
    appendIf(search, "app_id", detail.appId ?? "");
    appendIf(search, "user_id", detail.userId ?? "");
    appendIf(search, "recording_id", detail.recordingId ?? "");
    appendIf(search, "model", detail.model ?? "");
    appendIf(search, "machine", detail.machine ?? "");
    appendIf(search, "resource_type", detail.resourceType ?? "");
    search.set("step", detail.step ?? "day");
    appendGroups(search, detail.groups ?? []);
  } else if (kind === "overhead") {
    appendIf(search, "tenant_id", (filters as { tenantId?: string }).tenantId ?? "");
  } else if (kind === "machines") {
    appendIf(search, "machine", (filters as { machine?: string }).machine ?? "");
  }
  search.set("format", "csv");
  return withQuery(`/api/admin/export/${kind}`, search);
}

/** Rebuild CSV query parameters from an incoming panel request, keeping only known filters. */
export function buildCsvQuery(kind: ExportKind, source: URLSearchParams): URLSearchParams {
  const out = new URLSearchParams();
  const copy = (name: string) => {
    const value = source.get(name)?.trim();
    if (value) out.set(name, value.slice(0, 512));
  };
  copy("from");
  copy("to");
  if (kind === "usage" || kind === "costs") {
    for (const name of [
      "tenant_id",
      "app_id",
      "user_id",
      "recording_id",
      "model",
      "machine",
      "resource_type",
    ]) {
      copy(name);
    }
    const step = source.get("step")?.trim();
    if (step && (REPORT_STEPS as readonly string[]).includes(step)) out.set("step", step);
    for (const raw of source.getAll("group_by")) {
      for (const part of raw.split(",")) {
        const trimmed = part.trim();
        if ((REPORT_GROUPS as readonly string[]).includes(trimmed)) {
          out.append("group_by", trimmed);
        }
      }
    }
  } else if (kind === "overhead") {
    copy("tenant_id");
  } else if (kind === "machines") {
    copy("machine");
  }
  out.set("format", "csv");
  return out;
}

export interface VersionCursorFilters extends RangeFilters {
  tenantId: string;
  cursor: string;
  limit: number;
}

export function parseOverheadFilters(params: SearchParams): VersionCursorFilters & { step: ReportStep } {
  return {
    ...parseRangeFilters(params),
    tenantId: readParam(params, "tenant_id"),
    step: parseStep(params, "day") || "day",
    cursor: readParam(params, "cursor"),
    limit: readIntParam(params, "limit", 100, 1, 500),
  };
}

export function overheadHref(
  filters: Omit<VersionCursorFilters, "cursor"> & { step?: ReportStep },
  cursor = "",
  view?: string,
): string {
  const search = new URLSearchParams();
  appendIf(search, "from", filters.from);
  appendIf(search, "to", filters.to);
  appendIf(search, "tenant_id", filters.tenantId);
  if (filters.step) search.set("step", filters.step);
  if (filters.limit !== 100) search.set("limit", String(filters.limit));
  if (view) search.set("view", view);
  if (cursor) search.set("cursor", cursor);
  return withQuery("/overhead", search);
}

export interface PerformanceFilters extends RangeFilters {
  step: ReportStep | "";
}

export function parsePerformanceFilters(params: SearchParams): PerformanceFilters {
  return {
    ...parseRangeFilters(params),
    step: parseStep(params, ""),
  };
}

export function performanceHref(
  filters: PerformanceFilters,
  overrides: Partial<PerformanceFilters> = {},
): string {
  const merged = { ...filters, ...overrides };
  const search = new URLSearchParams();
  appendIf(search, "from", merged.from);
  appendIf(search, "to", merged.to);
  if (merged.step) search.set("step", merged.step);
  return withQuery("/performance", search);
}

export interface MachineFilters extends RangeFilters {
  machine: string;
  cursor: string;
  limit: number;
}

export function parseMachineFilters(params: SearchParams): MachineFilters {
  return {
    ...parseRangeFilters(params),
    machine: readParam(params, "machine"),
    cursor: readParam(params, "cursor"),
    limit: readIntParam(params, "limit", 100, 1, 500),
  };
}

export function machinesHref(
  filters: Omit<MachineFilters, "cursor">,
  cursor = "",
): string {
  const search = new URLSearchParams();
  appendIf(search, "from", filters.from);
  appendIf(search, "to", filters.to);
  appendIf(search, "machine", filters.machine);
  if (filters.limit !== 100) search.set("limit", String(filters.limit));
  if (cursor) search.set("cursor", cursor);
  return withQuery("/machines", search);
}

export interface AdminAuditFilters extends RangeFilters {
  tenantId: string;
  action: string;
  targetType: string;
  targetId: string;
  actorPrincipalId: string;
  actorKeyId: string;
  reportedActor: string;
  cursor: number | undefined;
  limit: number;
}

export function parseAdminAuditFilters(params: SearchParams): AdminAuditFilters {
  const cursorRaw = readParam(params, "cursor");
  const cursor = /^\d+$/.test(cursorRaw) ? Number(cursorRaw) : undefined;
  return {
    from: readParam(params, "after"),
    to: readParam(params, "before"),
    tenantId: readParam(params, "tenant_id"),
    action: readParam(params, "action"),
    targetType: readParam(params, "target_type"),
    targetId: readParam(params, "target_id"),
    actorPrincipalId: readParam(params, "actor_principal_id"),
    actorKeyId: readParam(params, "actor_key_id"),
    reportedActor: readParam(params, "reported_actor"),
    cursor,
    limit: readIntParam(params, "limit", 50, 1, 200),
  };
}

export interface ModelAuditFilters extends RangeFilters {
  tenantId: string;
  appId: string;
  sessionId: string;
  jobId: string;
  model: string;
  checksum: string;
  override: "" | "true" | "false";
  purpose: string;
  cursor: number | undefined;
  limit: number;
}

export function parseModelAuditFilters(params: SearchParams): ModelAuditFilters {
  const cursorRaw = readParam(params, "cursor");
  const cursor = /^\d+$/.test(cursorRaw) ? Number(cursorRaw) : undefined;
  const overrideRaw = readParam(params, "override");
  return {
    from: readParam(params, "after"),
    to: readParam(params, "before"),
    tenantId: readParam(params, "tenant_id"),
    appId: readParam(params, "app_id"),
    sessionId: readParam(params, "session_id"),
    jobId: readParam(params, "job_id"),
    model: readParam(params, "model"),
    checksum: readParam(params, "checksum"),
    override: overrideRaw === "true" || overrideRaw === "false" ? overrideRaw : "",
    purpose: readParam(params, "purpose"),
    cursor,
    limit: readIntParam(params, "limit", 50, 1, 500),
  };
}

export function auditHref(
  view: "admin" | "model",
  filters: AdminAuditFilters | ModelAuditFilters,
  overrides: { cursor?: number | undefined; view?: "admin" | "model" } = {},
): string {
  const search = new URLSearchParams();
  search.set("view", overrides.view ?? view);
  appendIf(search, "after", filters.from);
  appendIf(search, "before", filters.to);
  appendIf(search, "tenant_id", filters.tenantId);
  if (view === "admin") {
    const admin = filters as AdminAuditFilters;
    appendIf(search, "action", admin.action);
    appendIf(search, "target_type", admin.targetType);
    appendIf(search, "target_id", admin.targetId);
    appendIf(search, "actor_principal_id", admin.actorPrincipalId);
    appendIf(search, "actor_key_id", admin.actorKeyId);
    appendIf(search, "reported_actor", admin.reportedActor);
  } else {
    const model = filters as ModelAuditFilters;
    appendIf(search, "app_id", model.appId);
    appendIf(search, "session_id", model.sessionId);
    appendIf(search, "job_id", model.jobId);
    appendIf(search, "model", model.model);
    appendIf(search, "checksum", model.checksum);
    if (model.override) search.set("override", model.override);
    appendIf(search, "purpose", model.purpose);
  }
  if (filters.limit !== 50) search.set("limit", String(filters.limit));
  const cursor =
    "cursor" in overrides ? overrides.cursor : filters.cursor;
  if (cursor !== undefined) search.set("cursor", String(cursor));
  return withQuery("/audit", search);
}

export function formatUsd(value: string | number): string {
  const raw = typeof value === "number" ? value.toFixed(2) : value.trim();
  if (!raw) return "—";
  if (raw.startsWith("-")) return `-$${raw.slice(1)}`;
  return `$${raw}`;
}

export function formatNumber(value: number, digits = 2): string {
  if (!Number.isFinite(value)) return "—";
  return new Intl.NumberFormat("en-US", {
    maximumFractionDigits: digits,
  }).format(value);
}

export function formatSeconds(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return "—";
  if (value < 1) return `${Math.round(value * 1000)}ms`;
  if (value < 60) return `${formatNumber(value, 2)}s`;
  const minutes = Math.floor(value / 60);
  const seconds = Math.round(value % 60);
  if (minutes < 60) return `${minutes}m ${seconds}s`;
  const hours = Math.floor(minutes / 60);
  return `${hours}h ${minutes % 60}m`;
}

export function formatPercent(fraction: number): string {
  if (!Number.isFinite(fraction)) return "—";
  return `${formatNumber(fraction * 100, 1)}%`;
}

export function formatTimestamp(value: string | null | undefined): string {
  if (!value) return "—";
  return value;
}

export function indicatorSummary(indicators: ReportIndicator | undefined): {
  estimated: boolean;
  unpriced: boolean;
  settling: boolean;
} {
  if (!indicators) return { estimated: false, unpriced: false, settling: false };
  return {
    estimated: indicators.estimated || indicators.estimated_records > 0,
    unpriced: indicators.unpriced || indicators.unpriced_records > 0,
    settling: indicators.settling || indicators.provisional_records > 0,
  };
}

const BLOCKED_AUDIT_KEYS = new Set([
  "name",
  "app_name",
  "tenant_name",
  "user_reference",
  "transcript",
  "transcript_text",
  "audio",
  "audio_url",
  "prompt",
  "prompts",
  "hints",
  "draft_hints",
  "keyterms",
  "email",
  "reason",
]);

/** Recursively drops free-text and tenant-content keys before audit details reach HTML. */
export function sanitizeAuditValue(value: unknown, depth = 0): unknown {
  if (depth > 8) return "[truncated]";
  if (Array.isArray(value)) {
    return value.map((item) => sanitizeAuditValue(item, depth + 1));
  }
  if (value && typeof value === "object") {
    const out: Record<string, unknown> = {};
    for (const [key, child] of Object.entries(value as Record<string, unknown>)) {
      if (BLOCKED_AUDIT_KEYS.has(key.toLowerCase())) continue;
      out[key] = sanitizeAuditValue(child, depth + 1);
    }
    return out;
  }
  return value;
}

export function formatAuditValue(value: unknown): string {
  const sanitized = sanitizeAuditValue(value);
  if (sanitized === null || sanitized === undefined) return "—";
  if (typeof sanitized === "object") {
    const keys = Object.keys(sanitized as Record<string, unknown>);
    if (keys.length === 0) return "—";
    return JSON.stringify(sanitized, null, 2);
  }
  return String(sanitized);
}

const MODEL_AUDIT_SAFE_PARAMETERS = new Set([
  "language",
  "min_speakers",
  "max_speakers",
  "speaker_match_threshold",
  "stream_id",
  "channel_index",
  "filter_invented_text",
  "weight",
  "window_ms",
  "align_words",
  "settings_version",
  "invented_text_removed",
]);

/** Keeps only non-content inference settings from model audit parameters. */
export function visibleModelAuditParameters(parameters: unknown): Record<string, unknown> {
  if (!parameters || typeof parameters !== "object" || Array.isArray(parameters)) {
    return {};
  }
  const out: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(parameters as Record<string, unknown>)) {
    if (!MODEL_AUDIT_SAFE_PARAMETERS.has(key)) continue;
    if (key === "invented_text_removed" && value && typeof value === "object") {
      const counts: Record<string, unknown> = {};
      for (const [inner, count] of Object.entries(value as Record<string, unknown>)) {
        if (inner === "prompt_echo" || inner === "subtitle_credit") counts[inner] = count;
      }
      out[key] = counts;
    } else {
      out[key] = value;
    }
  }
  return out;
}

export function formatModelAuditParameters(parameters: unknown): string {
  const safe = visibleModelAuditParameters(parameters);
  return Object.keys(safe).length === 0 ? "—" : JSON.stringify(safe, null, 2);
}
