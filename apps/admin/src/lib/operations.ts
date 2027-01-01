import { PANEL_ROLES, ROLE_SCOPES, type AdminScope, type PanelRole } from "./roles";
import { readIntParam, readParam, type SearchParams } from "./reporting";

export interface SettingsValidation {
  valid: boolean;
  errors: string[];
  warnings: string[];
  changes: Array<{ key: string; before: unknown; after: unknown; locked: boolean }>;
  dangerous: { loosens_compliance: boolean; shortens_audit_retention: boolean };
}

export interface ActionState {
  ok: boolean;
  message?: string;
  error?: string;
  secret?: { label: string; value: string };
  validation?: SettingsValidation;
  reauth?: boolean;
  conflict?: boolean;
}

export type MutationAction = (
  state: ActionState | null,
  formData: FormData,
) => Promise<ActionState>;

export const TENANT_STATES = [
  "pending",
  "active",
  "suspended",
  "deleting",
  "rejected",
] as const;
export type TenantState = (typeof TENANT_STATES)[number];

export const QUOTA_DIMENSIONS = [
  "requests_per_minute",
  "uploaded_bytes_month",
  "processed_audio_seconds_month",
  "llm_tokens_month",
  "tts_characters_month",
  "concurrent_jobs",
  "concurrent_live_sessions",
  "stored_bytes",
  "ws_connections",
] as const;

export const RETENTION_KEYS = [
  "recordings",
  "conversations",
  "speech_requests",
  "speaker_samples",
  "usage_detail",
  "usage_rollup",
] as const;

export const SPEND_RESET_PERIODS = ["daily", "weekly", "monthly", "yearly"] as const;
export const RESET_UNITS = ["day", "week", "month"] as const;
export const COMPLIANCE_LEVELS = ["local", "private", "baa", "open"] as const;
export const APP_SCOPES = [
  "audio:write",
  "jobs:read",
  "live:use",
  "snippets:write",
  "tts:use",
  "conversation:use",
  "webhooks:manage",
  "metrics:read",
  "grants:manage",
  "compliance:override",
  "privacy:manage",
] as const;
export const TENANT_SCOPES = [
  "apps:manage",
  "clients:manage",
  "usage:read",
  "limits:manage",
  "contacts:manage",
  "messages:send",
] as const;
export const OAUTH_CLIENT_TYPES = [
  "secret",
  "private_key_jwt",
  "workload",
  "aws_role",
] as const;
export const OAUTH_ALGORITHMS = ["RS256", "ES256", "EdDSA", "PS256"] as const;

export const SETTING_DESCRIPTIONS: Record<string, string> = {
  "pipeline.asr": "Ordered ASR model slots with ROVER weights and sidecar URLs",
  "pipeline.diarization": "Diarization model or sub-stage model configuration",
  "pipeline.shadow": "Shadow evaluation ASR slots",
  "pipeline.alignment": "Optional forced word alignment stages",
  "worker.qa_flag_threshold": "Default review threshold in [0, 1]",
  "worker.asr_window_ms": "Maximum transcription segment window in milliseconds",
  "worker.confidence": "Per-model confidence calibration and review thresholds",
  "worker.second_check": "Loudness second-check thresholds",
  "worker.echo": "Two-track echo detection thresholds",
  "worker.filter_invented_text": "Toggle invented model text filters",
  "worker.concurrency": "Number of worker slots per process (1..=64)",
  "worker.rolling_correction_concurrency": "Number of rolling-correction slots per process (1..=64)",
  "retention.seconds": "Recording, transcript, and finished job retention in seconds",
  "retention.conversations_seconds": "Stopped conversation retention in seconds",
  "retention.speech_requests_seconds": "Speech request retention in seconds",
  "retention.speaker_samples_seconds": "Speaker sample retention in seconds",
  "retention.usage_detail_seconds": "Usage detail retention in seconds",
  "retention.usage_rollup_seconds": "Usage rollup retention in seconds",
  "audit.retention_seconds": "Model and admin audit retention in seconds",
  "compliance.default_level": "Deployment default compliance level",
  "compliance.loosest_level": "Hard ceiling for session compliance",
  "compliance.require_override_reason": "Require a reason when loosening session compliance",
  "tenants.default_limits": "Deployment-wide quota defaults for new tenants",
  "reporting.dollars_enabled": "Whether tenant reporting endpoints may return dollar amounts",
  "signup.mode": "Tenant sign-up mode: invite, approval, open, or closed",
  "signup.open_limits": "Low quota limits applied to open-mode sign-ups",
  "signup.open_spend_limit_usd": "Optional admin spend limit applied to open-mode sign-ups",
  "signup.open_cap": "Maximum number of open-mode tenants that may be created",
  "signup.rate_limit_per_hour": "Sign-up requests per source address per hour",
  "signup.address_rate_limit_per_hour": "Sign-up requests per email address per hour",
  "signup.deployment_rate_limit_per_hour": "Sign-up requests deployment-wide per hour",
  "signup.invite_ttl_seconds": "Default admin invite lifetime in seconds",
  "signup.admin_webhook_url": "Optional webhook URL notified of new sign-ups",
};

export function hasScope(role: PanelRole, scope: AdminScope): boolean {
  const scopes = ROLE_SCOPES[role];
  return scopes.includes("full") || scopes.includes(scope);
}

/** Write capability for tenant, app, key, quota, invite and spend APIs. */
export function canWriteTenants(role: PanelRole): boolean {
  return hasScope(role, "tenants");
}

/** Write capability for runtime settings, models and per-tenant settings. */
export function canWriteSettings(role: PanelRole): boolean {
  return hasScope(role, "settings");
}

/** Full-only capability used by admin credential management and panel access. */
export function canManageCredentials(role: PanelRole): boolean {
  return hasScope(role, "full");
}

/** Full-only capability for loosening compliance or shortening audit retention. The admin API enforces this; panels use it only to explain the permission difference. */
export function canDangerousSettings(role: PanelRole): boolean {
  return hasScope(role, "full");
}

export function canReadOperations(role: PanelRole): boolean {
  return PANEL_ROLES.includes(role);
}

export function sanitizeReturnPath(raw: unknown, fallback = "/"): string {
  if (typeof raw !== "string") return fallback;
  const trimmed = raw.trim();
  if (
    !trimmed.startsWith("/") ||
    trimmed.startsWith("//") ||
    trimmed.includes("\\") ||
    /[\r\n]/.test(trimmed)
  ) {
    return fallback;
  }
  try {
    const base = "http://panel.invalid";
    const url = new URL(trimmed, base);
    if (url.origin !== base) return fallback;
    return `${url.pathname}${url.search}`;
  } catch {
    return fallback;
  }
}

export function withMessage(
  path: string,
  key: "notice" | "error",
  message: string,
): string {
  const [base, query = ""] = path.split("?");
  const search = new URLSearchParams(query);
  search.delete("notice");
  search.delete("error");
  search.set(key, message);
  return `${base}?${search.toString()}`;
}

export function isLockedSetting(locked: readonly string[], key: string): boolean {
  return locked.some(
    (entry) => key === entry || key.startsWith(`${entry}.`),
  );
}

export type SettingInputKind = "boolean" | "number" | "string" | "json";

export function settingInputKind(value: unknown): SettingInputKind {
  if (typeof value === "boolean") return "boolean";
  if (typeof value === "number") return "number";
  if (typeof value === "string") return "string";
  return "json";
}

export function formatSettingInput(value: unknown, kind: SettingInputKind): string {
  if (kind === "json") return JSON.stringify(value ?? null, null, 2);
  if (value === null || value === undefined) return "";
  return String(value);
}

export function parseSettingInput(kind: SettingInputKind, raw: string): unknown {
  if (kind === "json") {
    try {
      return JSON.parse(raw);
    } catch {
      throw new Error("Invalid JSON value");
    }
  }
  if (kind === "boolean") {
    if (raw !== "true" && raw !== "false") {
      throw new Error("Boolean must be true or false");
    }
    return raw === "true";
  }
  if (kind === "number") {
    const trimmed = raw.trim();
    const value = Number(trimmed);
    if (trimmed === "" || !Number.isFinite(value)) {
      throw new Error("Value must be a finite number");
    }
    return value;
  }
  return raw;
}

export function splitList(raw: string): string[] {
  return raw
    .split(/[\n,]+/)
    .map((value) => value.trim())
    .filter(Boolean);
}

export function parseKeyValueNumbers(raw: string): Record<string, number> {
  const out: Record<string, number> = {};
  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const separator = trimmed.indexOf("=");
    if (separator <= 0 || separator === trimmed.length - 1) {
      throw new Error(`Expected key=value, got "${trimmed}"`);
    }
    const key = trimmed.slice(0, separator).trim();
    const valueText = trimmed.slice(separator + 1).trim();
    if (!key || !/^-?\d+$/.test(valueText)) {
      throw new Error(`Expected an integer for "${key}"`);
    }
    const value = Number(valueText);
    if (!Number.isSafeInteger(value)) {
      throw new Error(`Integer for "${key}" is out of range`);
    }
    out[key] = value;
  }
  return out;
}

export function formatKeyValueNumbers(values: Record<string, number>): string {
  return Object.entries(values)
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([key, value]) => `${key}=${value}`)
    .join("\n");
}

/** Adds non-negative decimal strings exactly; returns "—" if any input is not decimal. */
export function sumDecimalStrings(values: readonly string[]): string {
  const parsed: Array<{ sign: bigint; digits: string; scale: number }> = [];
  let scale = 0;
  for (const raw of values) {
    const match = /^(-?)(\d+)(?:\.(\d+))?$/.exec(raw.trim());
    if (!match) return "—";
    const decimals = match[3] ?? "";
    scale = Math.max(scale, decimals.length);
    parsed.push({
      sign: match[1] === "-" ? -1n : 1n,
      digits: `${match[2]}${decimals}`,
      scale: decimals.length,
    });
  }
  let total = 0n;
  for (const item of parsed) {
    const padded = item.digits + "0".repeat(scale - item.scale);
    total += item.sign * BigInt(padded);
  }
  if (total === 0n) return "0";
  const negative = total < 0n;
  const absolute = negative ? -total : total;
  const digits = absolute.toString().padStart(scale + 1, "0");
  const whole = digits.slice(0, digits.length - scale);
  const fraction = digits.slice(digits.length - scale).replace(/0+$/, "");
  return `${negative ? "-" : ""}${whole}${fraction ? `.${fraction}` : ""}`;
}

export function isTenantState(value: string): value is TenantState {
  return (TENANT_STATES as readonly string[]).includes(value);
}

export interface TenantListFilters {
  state: string;
  limit: number;
}

export function parseTenantFilters(params: SearchParams): TenantListFilters {
  const state = readParam(params, "state");
  return {
    state: isTenantState(state) ? state : "",
    limit: readIntParam(params, "limit", 100, 1, 200),
  };
}

export function tenantListHref(
  filters: TenantListFilters,
  cursor = "",
): string {
  const search = new URLSearchParams();
  if (filters.state) search.set("state", filters.state);
  if (filters.limit !== 100) search.set("limit", String(filters.limit));
  if (cursor) search.set("cursor", cursor);
  const query = search.toString();
  return query ? `/tenants?${query}` : "/tenants";
}

export interface EmailFilters {
  tenantId: string;
  messageType: string;
  after: string;
  before: string;
}

export function parseEmailFilters(params: SearchParams): EmailFilters {
  return {
    tenantId: readParam(params, "tenant_id"),
    messageType: readParam(params, "message_type"),
    after: readParam(params, "after"),
    before: readParam(params, "before"),
  };
}

export function emailHref(filters: EmailFilters): string {
  const search = new URLSearchParams();
  if (filters.tenantId) search.set("tenant_id", filters.tenantId);
  if (filters.messageType) search.set("message_type", filters.messageType);
  if (filters.after) search.set("after", filters.after);
  if (filters.before) search.set("before", filters.before);
  const query = search.toString();
  return query ? `/email?${query}` : "/email";
}

export interface ModelFilters {
  modelId: string;
  modelVersion: string;
  outcome: string;
  after: string;
  before: string;
  cursor: string;
  evalCursor: string;
  shadowCursor: string;
  limit: number;
}

export function parseModelFilters(params: SearchParams): ModelFilters {
  const outcome = readParam(params, "outcome");
  return {
    modelId: readParam(params, "model_id"),
    modelVersion: readParam(params, "model_version"),
    outcome: outcome === "succeeded" || outcome === "failed" ? outcome : "",
    after: readParam(params, "after"),
    before: readParam(params, "before"),
    cursor: readParam(params, "cursor"),
    evalCursor: readParam(params, "eval_cursor"),
    shadowCursor: readParam(params, "shadow_cursor"),
    limit: readIntParam(params, "limit", 50, 1, 200),
  };
}

export function modelsHref(
  filters: ModelFilters,
  overrides: Partial<ModelFilters> = {},
): string {
  const merged = { ...filters, ...overrides };
  const search = new URLSearchParams();
  if (merged.modelId) search.set("model_id", merged.modelId);
  if (merged.modelVersion) search.set("model_version", merged.modelVersion);
  if (merged.outcome) search.set("outcome", merged.outcome);
  if (merged.after) search.set("after", merged.after);
  if (merged.before) search.set("before", merged.before);
  if (merged.cursor) search.set("cursor", merged.cursor);
  if (merged.evalCursor) search.set("eval_cursor", merged.evalCursor);
  if (merged.shadowCursor) search.set("shadow_cursor", merged.shadowCursor);
  if (merged.limit !== 50) search.set("limit", String(merged.limit));
  const query = search.toString();
  return query ? `/models?${query}` : "/models";
}

export function settingsHref(
  options: { version?: string; before?: string; notice?: string; error?: string } = {},
): string {
  const search = new URLSearchParams();
  if (options.version) search.set("version", options.version);
  if (options.before) search.set("before", options.before);
  if (options.notice) search.set("notice", options.notice);
  if (options.error) search.set("error", options.error);
  const query = search.toString();
  return query ? `/settings?${query}` : "/settings";
}

export function adminAccessHref(
  options: { notice?: string; error?: string } = {},
): string {
  const search = new URLSearchParams();
  if (options.notice) search.set("notice", options.notice);
  if (options.error) search.set("error", options.error);
  const query = search.toString();
  return query ? `/admin-access?${query}` : "/admin-access";
}
