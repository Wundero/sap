const IDS = {
  tenant: "11111111-1111-1111-1111-111111111111",
  otherTenant: "22222222-2222-2222-2222-222222222222",
  app: "33333333-3333-3333-3333-333333333333",
  actor: "88888888-8888-8888-8888-888888888888",
  key: "99999999-9999-9999-9999-999999999999",
};

const SENTINELS = {
  appName: "Secret App Name",
  tenantName: "Secret Tenant Name",
  userReference: "secret-user-reference",
  transcript: "secret transcript content",
  audio: "https://audio.example.test/secret-audio",
  draftHint: "secret draft hint",
  reason: "secret free text reason",
  email: "patient-secret@example.test",
};

type Role = "viewer" | "billing" | "operator" | "owner";

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json", "cache-control": "no-store" },
  });
}

function privacyExtras(includeName = true) {
  return {
    ...(includeName ? { name: SENTINELS.appName } : {}),
    app_name: SENTINELS.appName,
    user_reference: SENTINELS.userReference,
    transcript: SENTINELS.transcript,
    audio_url: SENTINELS.audio,
    draft_hints: [SENTINELS.draftHint],
    email: SENTINELS.email,
    address: SENTINELS.email,
    reason: SENTINELS.reason,
  };
}

function hasScope(role: Role, scope: string): boolean {
  if (role === "owner") return true;
  const scopes: Record<Exclude<Role, "owner">, string[]> = {
    viewer: ["read_only"],
    billing: ["read_only", "billing"],
    operator: ["read_only", "tenants", "settings"],
  };
  return scopes[role].includes(scope);
}

function deny(role: Role, scope: string): Response | null {
  return hasScope(role, scope)
    ? null
    : json({ error: "forbidden", message: `missing ${scope}` }, 403);
}

function now(): string {
  return new Date().toISOString().replace(/\.\d{3}Z$/, "Z");
}

let counter = 0;
function nextId(prefix: string): string {
  counter += 1;
  const hex = counter.toString(16).padStart(12, "0");
  return `${prefix}-0000-4000-8000-${hex}`;
}

const TENANT_DEFAULTS = {
  limits: {} as Record<string, number>,
  spend_reset_period: null as string | null,
  markup_bps: null as number | null,
  compliance_level: null as string | null,
  allowed_models: [] as string[],
  retention: {} as Record<string, number>,
  reason: null as string | null,
  updated_by: null as string | null,
};

const tenants = [
  {
    id: IDS.tenant,
    name: "Example Tenancy",
    state: "active",
    created_at: "2026-03-01T00:00:00Z",
    updated_at: "2026-03-02T00:00:00Z",
  },
  {
    id: IDS.otherTenant,
    name: "Pending Organization",
    state: "pending",
    created_at: "2026-03-01T01:00:00Z",
    updated_at: "2026-03-01T01:00:00Z",
  },
];

interface Invite {
  id: string;
  status: string;
  preset_limits: Record<string, number>;
  preset_spend_limit_usd: string | null;
  preset_markup_bps: number | null;
  preset_compliance_level: string | null;
  created_at: string;
  expires_at: string;
  consumed_at: string | null;
  consumed_tenant_id: string | null;
  revoked_at: string | null;
}

const invites: Invite[] = [
  {
    id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
    status: "pending",
    preset_limits: { concurrent_jobs: 2 },
    preset_spend_limit_usd: "100",
    preset_markup_bps: 100,
    preset_compliance_level: "private",
    created_at: "2026-03-01T00:00:00Z",
    expires_at: "2026-03-08T00:00:00Z",
    consumed_at: null,
    consumed_tenant_id: null,
    revoked_at: null,
  },
];

const tenantSettings = new Map<string, Record<string, unknown>>();
const spendLimits = new Map<string, Record<string, unknown>>();
const budgetAlerts = new Map<string, Record<string, unknown>>();
const alertHistory = new Map<string, Array<Record<string, unknown>>>();
const tenantKeys = new Map<string, Array<Record<string, unknown>>>();
const apps: Array<{ id: string; tenant_id: string; principal_id: string | null; created_at: string }> = [
  {
    id: IDS.app,
    tenant_id: IDS.tenant,
    principal_id: "44444444-4444-4444-4444-444444444444",
    created_at: "2026-03-01T00:02:00Z",
  },
];
const appKeys = new Map<string, Array<Record<string, unknown>>>();
const destinations = new Map<string, Array<{ name: string }>>();
const speakerSources = new Map<string, Array<{ name: string }>>();
const quotas: Array<Record<string, unknown>> = [
  {
    id: "qqqqqqqq-qqqq-4qqq-8qqq-qqqqqqqqqqqq",
    tenant_id: IDS.tenant,
    app_id: null,
    scope_kind: "tenant",
    dimension: "concurrent_jobs",
    limit_value: 2,
    created_at: "2026-03-01T00:00:00Z",
  },
];
const oauthClients: Array<Record<string, unknown>> = [];
const oidcIdentities: Array<Record<string, unknown>> = [
  {
    id: "iiiiiiii-iiii-4iii-8iii-iiiiiiiiiiii",
    app_id: IDS.app,
    principal_id: "44444444-4444-4444-4444-444444444444",
    tenant_id: IDS.tenant,
    issuer: "https://issuer.example.test",
    role: "member",
    scopes: ["jobs:read"],
    disabled_at: null,
    created_at: "2026-03-01T00:03:00Z",
    ...privacyExtras(),
  },
];

function emptySettings(tenantId: string) {
  return {
    tenant_id: tenantId,
    ...TENANT_DEFAULTS,
    limits: {},
    retention: {},
    allowed_models: [],
    reason: null,
    updated_by: null,
    updated_at: now(),
  };
}

function defaultSpend(tenantId: string) {
  return {
    tenant_id: tenantId,
    admin_limit_usd: defaults.admin_limit_usd,
    tenant_limit_usd: defaults.tenant_limit_usd,
    effective_limit_usd:
      defaults.tenant_limit_usd && defaults.admin_limit_usd
        ? defaults.tenant_limit_usd < defaults.admin_limit_usd
          ? defaults.tenant_limit_usd
          : defaults.admin_limit_usd
        : (defaults.tenant_limit_usd ?? defaults.admin_limit_usd),
    current_spend_usd: "12.3400",
    reserved_spend_usd: "1.0000",
    period: {
      length: defaults.period_length,
      unit: defaults.period_unit,
      start_date: defaults.period_start_date,
      period_start: "2026-03-01T00:00:00Z",
      next_reset_at: "2026-04-01T00:00:00Z",
    },
    pending_period: null,
    updated_at: now(),
  };
}

function defaultAlerts(tenantId: string) {
  return {
    tenant_id: tenantId,
    admin_limit_usd: defaults.admin_limit_usd,
    tenant_limit_usd: defaults.tenant_limit_usd,
    effective_limit_usd: defaults.tenant_limit_usd ?? defaults.admin_limit_usd,
    current_spend_usd: "12.3400",
    reserved_spend_usd: "1.0000",
    period: {
      length: defaults.period_length,
      unit: defaults.period_unit,
      start_date: defaults.period_start_date,
      period_start: "2026-03-01T00:00:00Z",
      next_reset_at: "2026-04-01T00:00:00Z",
    },
    alerts: defaults.alert_amounts_usd.map((amount) => ({
      amount_usd: amount,
      active: true,
    })),
    updated_at: now(),
  };
}

const defaults = {
  admin_limit_usd: "100" as string | null,
  tenant_limit_usd: "50" as string | null,
  period_unit: "month" as "day" | "week" | "month",
  period_length: 1,
  period_start_date: "2026-03-01",
  alert_amounts_usd: ["1", "100", "1000"] as string[],
  updated_at: "2026-03-01T00:00:00Z",
};

for (const tenant of tenants) {
  tenantSettings.set(
    tenant.id,
    tenant.id === IDS.tenant
      ? {
          tenant_id: tenant.id,
          limits: { concurrent_jobs: 2 },
          spend_reset_period: "monthly",
          markup_bps: 100,
          compliance_level: "private",
          allowed_models: ["whisper-large@v3"],
          retention: { recordings: 2592000 },
          reason: SENTINELS.reason,
          updated_by: "owner-1",
          updated_at: "2026-03-02T00:00:00Z",
          ...privacyExtras(false),
        }
      : emptySettings(tenant.id),
  );
  spendLimits.set(tenant.id, defaultSpend(tenant.id));
  budgetAlerts.set(tenant.id, defaultAlerts(tenant.id));
  alertHistory.set(tenant.id, []);
}
alertHistory.set(IDS.tenant, [
  {
    id: "alert-history-1",
    batch_id: "batch-1",
    tenant_id: IDS.tenant,
    kind: "threshold",
    threshold_usd: "1",
    current_spend_usd: "1.0500",
    limit_usd: "50",
    period_start: "2026-03-01T00:00:00Z",
    triggered_at: "2026-03-02T00:00:00Z",
    ...privacyExtras(),
  },
]);
tenantKeys.set(IDS.tenant, [
  {
    id: "tttttttt-tttt-4ttt-8ttt-tttttttttttt",
    principal_id: IDS.actor,
    role: "tenant_admin",
    scopes: ["apps:manage", "usage:read"],
    expires_at: null,
    revoked_at: null,
    created_at: "2026-03-01T00:00:00Z",
    last_used_at: null,
    ...privacyExtras(),
  },
]);
appKeys.set(IDS.app, [
  {
    id: "kkkkkkkk-kkkk-4kkk-8kkk-kkkkkkkkkkkk",
    principal_id: "44444444-4444-4444-4444-444444444444",
    principal_kind: "app",
    role: "member",
    scopes: ["jobs:read"],
    tenant_id: IDS.tenant,
    app_id: IDS.app,
    expires_at: null,
    revoked_at: null,
    created_at: "2026-03-01T00:00:00Z",
    last_used_at: null,
    ...privacyExtras(),
  },
]);
destinations.set(IDS.app, [{ name: "local" }]);
speakerSources.set(IDS.app, [{ name: "enrollment" }]);
oauthClients.push({
  id: "oooooooo-oooo-4ooo-8ooo-oooooooooooo",
  tenant_id: IDS.tenant,
  app_id: IDS.app,
  name: SENTINELS.appName,
  client_type: "secret",
  allowed_scopes: ["jobs:read"],
  allowed_algorithms: [],
  jwks_url: null,
  workload_issuer: null,
  workload_audience: null,
  workload_subject_patterns: [],
  aws_role_arn: null,
  keys: [],
  registration_source: "management",
  registration_token_id: null,
  metadata_document_url: null,
  expires_at: null,
  last_used_at: null,
  created_at: "2026-03-01T00:00:00Z",
  revoked_at: null,
  ...privacyExtras(),
});

let nextCredentialCounter = 0;
const credentials: Array<Record<string, unknown>> = [
  {
    id: IDS.key,
    app_id: null,
    created_at: "2026-03-01T00:00:00Z",
    expires_at: null,
    last_used_at: null,
    principal_id: IDS.actor,
    principal_kind: "sysadmin",
    revoked_at: null,
    role: "sysadmin",
    scopes: ["read_only"],
    tenant_id: null,
    ...privacyExtras(),
  },
];

const suppressions = [
  {
    ...privacyExtras(),
    address_hash: "hash-bounce-1",
    cleared_at: null as string | null,
    created_at: "2026-03-01T00:00:00Z",
    provider_message_id: "provider-msg-1",
    reason: "bounce",
    updated_at: "2026-03-01T00:00:00Z",
  },
  {
    ...privacyExtras(),
    address_hash: "hash-cleared-1",
    cleared_at: "2026-03-02T00:00:00Z",
    created_at: "2026-03-01T00:00:00Z",
    provider_message_id: "provider-msg-2",
    reason: "complaint",
    updated_at: "2026-03-02T00:00:00Z",
  },
];

const models = [
  {
    model_id: "whisper-large",
    active_version: "v3" as string | null,
    active_checksum: "a".repeat(64),
    backend: "native",
    commercial_use: "allowed",
    compliance_level: "private",
    spdx: "MIT",
    versions: 2,
  },
  {
    model_id: "diarization",
    active_version: "v1" as string | null,
    active_checksum: "d".repeat(64),
    backend: "onnx",
    commercial_use: "allowed",
    compliance_level: "private",
    spdx: "Apache-2.0",
    versions: 1,
  },
];
const modelVersions = [
  {
    model_id: "whisper-large",
    model_version: "v3",
    checksum: "a".repeat(64),
    active: true,
    activated_at: "2026-03-01T00:00:00Z",
    retired_at: null as string | null,
  },
  {
    model_id: "whisper-large",
    model_version: "v2",
    checksum: "b".repeat(64),
    active: false,
    activated_at: "2026-02-01T00:00:00Z",
    retired_at: "2026-03-01T00:00:00Z",
  },
  {
    model_id: "diarization",
    model_version: "v1",
    checksum: "d".repeat(64),
    active: true,
    activated_at: "2026-03-01T00:00:00Z",
    retired_at: null as string | null,
  },
];
const evaluations = [
  {
    id: "eval-1",
    model_id: "whisper-large",
    model_version: "v4",
    checksum: "c".repeat(64),
    golden_version: "v2026.1",
    golden_commit: "abc123",
    split: "dev",
    candidate_system: "candidate",
    current_system: "current",
    passed: true,
    missing_items: 0,
    failed_metrics: 0,
    metrics: [{ slot: "wer", candidate: 0.12, current: 0.15, passed: true }],
    created_at: "2026-03-02T00:00:00Z",
    ...privacyExtras(),
  },
];
const shadows = [
  {
    id: "shadow-1",
    model_id: "whisper-large",
    model_version: "v4",
    checksum: "c".repeat(64),
    session_id: "66666666-6666-6666-6666-666666666666",
    job_id: null,
    outcome: "succeeded",
    error_code: null,
    latency_ms: 1250,
    utterances: 8,
    created_at: "2026-03-02T00:00:00Z",
    ...privacyExtras(),
  },
  {
    id: "shadow-2",
    model_id: "whisper-large",
    model_version: "v4",
    checksum: "c".repeat(64),
    session_id: null,
    job_id: null,
    outcome: "failed",
    error_code: "timeout",
    latency_ms: 5000,
    utterances: null,
    created_at: "2026-03-02T00:01:00Z",
    ...privacyExtras(),
  },
];

const BASE_SETTINGS: Record<string, unknown> = {
  "pipeline.asr": [
    { id: "whisper-large", version: "v3", weight: 0.8, url: "http://onnx-whisper:8081" },
    { id: "qwen3-asr", version: "v1", weight: 1.0, url: "http://vllm-qwen3-asr:8000" },
  ],
  "pipeline.diarization": null,
  "pipeline.shadow": [],
  "pipeline.alignment": [],
  "worker.qa_flag_threshold": 0.7,
  "worker.asr_window_ms": 30000,
  "worker.concurrency": 2,
  "worker.filter_invented_text": true,
  "retention.seconds": 2592000,
  "audit.retention_seconds": 189216000,
  "compliance.default_level": "private",
  "compliance.loosest_level": "baa",
  "compliance.require_override_reason": true,
  "reporting.dollars_enabled": true,
  "signup.mode": "invite",
};
const settingsLocked = ["worker.qa_flag_threshold", "compliance.loosest_level"];
const settingsState = {
  version: 2,
  settings: structuredClone(BASE_SETTINGS),
  history: [
    {
      version: 1,
      after: structuredClone(BASE_SETTINGS),
      before: {},
      author: "system",
      reason: "initial configuration",
      validation: { valid: true, errors: [], warnings: [], changes: [], dangerous: { loosens_compliance: false, shortens_audit_retention: false } },
      restored_from: null as number | null,
      created_at: "2026-03-01T00:00:00Z",
    },
    {
      version: 2,
      after: structuredClone(BASE_SETTINGS),
      before: structuredClone(BASE_SETTINGS),
      author: "owner-1",
      reason: "baseline",
      validation: { valid: true, errors: [], warnings: [], changes: [], dangerous: { loosens_compliance: false, shortens_audit_retention: false } },
      restored_from: null as number | null,
      created_at: "2026-03-02T00:00:00Z",
    },
  ],
};

const initialState = structuredClone({
  tenants,
  invites,
  tenantSettings,
  spendLimits,
  budgetAlerts,
  alertHistory,
  tenantKeys,
  apps,
  appKeys,
  destinations,
  speakerSources,
  quotas,
  oauthClients,
  oidcIdentities,
  credentials,
  suppressions,
  models,
  modelVersions,
  evaluations,
  shadows,
  settingsState,
  defaults,
  counter,
});

export function resetFakeOperations(): void {
  const copy = structuredClone(initialState);
  tenants.splice(0, tenants.length, ...copy.tenants);
  invites.splice(0, invites.length, ...copy.invites);
  apps.splice(0, apps.length, ...copy.apps);
  quotas.splice(0, quotas.length, ...copy.quotas);
  oauthClients.splice(0, oauthClients.length, ...copy.oauthClients);
  oidcIdentities.splice(0, oidcIdentities.length, ...copy.oidcIdentities);
  credentials.splice(0, credentials.length, ...copy.credentials);
  suppressions.splice(0, suppressions.length, ...copy.suppressions);
  models.splice(0, models.length, ...copy.models);
  modelVersions.splice(0, modelVersions.length, ...copy.modelVersions);
  evaluations.splice(0, evaluations.length, ...copy.evaluations);
  shadows.splice(0, shadows.length, ...copy.shadows);
  tenantSettings.clear();
  for (const [key, value] of copy.tenantSettings) tenantSettings.set(key, value);
  spendLimits.clear();
  for (const [key, value] of copy.spendLimits) spendLimits.set(key, value);
  budgetAlerts.clear();
  for (const [key, value] of copy.budgetAlerts) budgetAlerts.set(key, value);
  alertHistory.clear();
  for (const [key, value] of copy.alertHistory) alertHistory.set(key, value);
  tenantKeys.clear();
  for (const [key, value] of copy.tenantKeys) tenantKeys.set(key, value);
  appKeys.clear();
  for (const [key, value] of copy.appKeys) appKeys.set(key, value);
  destinations.clear();
  for (const [key, value] of copy.destinations) destinations.set(key, value);
  speakerSources.clear();
  for (const [key, value] of copy.speakerSources) speakerSources.set(key, value);
  settingsState.version = copy.settingsState.version;
  settingsState.settings = copy.settingsState.settings;
  settingsState.history = copy.settingsState.history;
  Object.assign(defaults, copy.defaults);
  counter = copy.counter;
}

const COMPLIANCE_RANK: Record<string, number> = { local: 0, private: 1, baa: 2, open: 3 };

function isLocked(locked: string[], key: string): boolean {
  return locked.some((entry) => key === entry || key.startsWith(`${entry}.`));
}

function settingChanges(before: Record<string, unknown>, after: Record<string, unknown>) {
  const keys = [...new Set([...Object.keys(before), ...Object.keys(after)])].sort();
  return keys
    .filter((key) => JSON.stringify(before[key]) !== JSON.stringify(after[key]))
    .map((key) => ({
      key,
      before: before[key],
      after: after[key],
      locked: isLocked(settingsLocked, key),
    }));
}

function dangerousChanges(before: Record<string, unknown>, after: Record<string, unknown>) {
  const looseCompliance =
    (COMPLIANCE_RANK[String(after["compliance.default_level"])] ?? 0) >
      (COMPLIANCE_RANK[String(before["compliance.default_level"])] ?? 0) ||
    (COMPLIANCE_RANK[String(after["compliance.loosest_level"])] ?? 0) >
      (COMPLIANCE_RANK[String(before["compliance.loosest_level"])] ?? 0) ||
    (before["compliance.require_override_reason"] === true &&
      after["compliance.require_override_reason"] === false);
  const shorterAudit =
    Number(after["audit.retention_seconds"]) < Number(before["audit.retention_seconds"]);
  return {
    loosens_compliance: looseCompliance,
    shortens_audit_retention: shorterAudit,
  };
}

function previewValidation(patch: Record<string, unknown>) {
  const errors: string[] = [];
  const warnings: string[] = [];
  const candidate = { ...settingsState.settings };
  for (const [key, value] of Object.entries(patch)) {
    if (!(key in BASE_SETTINGS)) {
      errors.push(`unknown setting '${key}'`);
      continue;
    }
    if (isLocked(settingsLocked, key) && JSON.stringify(value) !== JSON.stringify(settingsState.settings[key])) {
      errors.push(`setting '${key}' is locked by the deployment configuration file`);
      continue;
    }
    candidate[key] = value;
  }
  const threshold = candidate["worker.qa_flag_threshold"];
  if (typeof threshold !== "number" || threshold < 0 || threshold > 1) {
    errors.push("worker.qa_flag_threshold must be a number between 0 and 1");
  }
  const dangerous = dangerousChanges(settingsState.settings, candidate);
  if (dangerous.loosens_compliance || dangerous.shortens_audit_retention) {
    warnings.push("this change requires full admin permission and a non-empty reason");
  }
  return {
    valid: errors.length === 0,
    errors,
    warnings,
    changes: settingChanges(settingsState.settings, candidate),
    dangerous,
  };
}

function findTenant(id: string) {
  return tenants.find((tenant) => tenant.id === id);
}

async function readBody(request: Request): Promise<Record<string, unknown>> {
  if (request.method === "GET" || request.method === "HEAD") return {};
  const text = await request.text();
  if (!text) return {};
  try {
    const parsed = JSON.parse(text) as unknown;
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : {};
  } catch {
    return {};
  }
}

export async function handleFakeOperations(
  request: Request,
  url: URL,
  role: Role,
): Promise<Response | null> {
  const path = url.pathname;
  const method = request.method;
  const body = await readBody(request);
  const query = url.searchParams;

  if (path === "/v1/admin/tenants" && method === "GET") {
    const stateFilter = query.get("state");
    return json({
      tenants: tenants
        .filter((tenant) => !stateFilter || tenant.state === stateFilter)
        .map((tenant) => ({ ...tenant, ...privacyExtras(false), name: tenant.name })),
      next_cursor: null,
    });
  }
  if (path === "/v1/admin/tenants" && method === "POST") {
    const forbidden = deny(role, "tenants");
    if (forbidden) return forbidden;
    const id = nextId("10000000");
    const tenant = {
      id,
      name: String(body.name ?? "New tenant"),
      state: String(body.state ?? "active"),
      created_at: now(),
      updated_at: now(),
    };
    tenants.push(tenant);
    tenantSettings.set(id, emptySettings(id));
    spendLimits.set(id, defaultSpend(id));
    budgetAlerts.set(id, defaultAlerts(id));
    alertHistory.set(id, []);
    tenantKeys.set(id, []);
    return json({ id, state: tenant.state });
  }

  const tenantMatch = /^\/v1\/admin\/tenants\/([^/]+)(?:\/(suspend|activate|approve|reject|settings|spend-limit|spend-period|budget-alerts|budget-alerts\/history|keys))?$/.exec(path);
  if (tenantMatch) {
    const tenantId = decodeURIComponent(tenantMatch[1]);
    const action = tenantMatch[2] ?? "";
    const tenant = findTenant(tenantId);
    if (action === "settings") {
      if (method === "GET") {
        const denied = deny(role, "read_only");
        if (denied) return denied;
        if (!tenant) return json({ error: "not_found" }, 404);
        return json(tenantSettings.get(tenantId) ?? emptySettings(tenantId));
      }
      if (method === "PUT") {
        const denied = deny(role, "settings");
        if (denied) return denied;
        if (!tenant) return json({ error: "not_found" }, 404);
        const required = body.compliance_level;
        const current = tenantSettings.get(tenantId) as Record<string, unknown>;
        if (
          typeof required === "string" &&
          (COMPLIANCE_RANK[required] ?? 0) > (COMPLIANCE_RANK[String(current?.compliance_level ?? "private")] ?? 0) &&
          role !== "owner"
        ) {
          return json({ error: "forbidden", message: "loosening compliance requires full permission" }, 403);
        }
        const updated = {
          tenant_id: tenantId,
          limits: (body.limits as Record<string, number> | undefined) ?? {},
          spend_reset_period: (body.spend_reset_period as string | undefined) ?? null,
          markup_bps: (body.markup_bps as number | undefined) ?? null,
          compliance_level: (body.compliance_level as string | undefined) ?? null,
          allowed_models: (body.allowed_models as string[] | undefined) ?? [],
          retention: (body.retention as Record<string, number> | undefined) ?? {},
          reason: SENTINELS.reason,
          updated_by: "owner-1",
          updated_at: now(),
          ...privacyExtras(false),
        };
        tenantSettings.set(tenantId, updated);
        return json(updated);
      }
      if (method === "DELETE") {
        const denied = deny(role, "settings");
        if (denied) return denied;
        if (!tenant) return json({ error: "not_found" }, 404);
        tenantSettings.set(tenantId, emptySettings(tenantId));
        return json({ deleted: true });
      }
    }
    if (action === "spend-limit") {
      if (method === "GET") {
        const denied = deny(role, "read_only");
        if (denied) return denied;
        if (!tenant) return json({ error: "not_found" }, 404);
        return json(spendLimits.get(tenantId) ?? defaultSpend(tenantId));
      }
      if (method === "PUT") {
        const denied = deny(role, "tenants");
        if (denied) return denied;
        if (!tenant) return json({ error: "not_found" }, 404);
        const current = spendLimits.get(tenantId) ?? defaultSpend(tenantId);
        const adminLimit = body.limit_usd === null || body.limit_usd === undefined ? null : String(body.limit_usd);
        const updated = {
          ...current,
          admin_limit_usd: adminLimit,
          effective_limit_usd:
            adminLimit && current.tenant_limit_usd
              ? String(adminLimit) < String(current.tenant_limit_usd)
                ? adminLimit
                : current.tenant_limit_usd
              : adminLimit ?? current.tenant_limit_usd,
          updated_at: now(),
        };
        spendLimits.set(tenantId, updated);
        return json(updated);
      }
    }
    if (action === "spend-period" && method === "PUT") {
      const denied = deny(role, "tenants");
      if (denied) return denied;
      if (!tenant) return json({ error: "not_found" }, 404);
      const current = spendLimits.get(tenantId) ?? defaultSpend(tenantId);
      const period = current.period as Record<string, unknown>;
      const updated = {
        ...current,
        period: {
          ...period,
          length: Number(body.length ?? period.length),
          unit: String(body.unit ?? period.unit),
          start_date: String(body.start_date ?? period.start_date),
        },
        current_spend_usd: body.start_new_period_now ? "0" : current.current_spend_usd,
        pending_period: body.start_new_period_now
          ? null
          : {
              length: Number(body.length ?? period.length),
              unit: String(body.unit ?? period.unit),
              start_date: String(body.start_date ?? period.start_date),
              effective_at: "2026-04-01T00:00:00Z",
            },
        updated_at: now(),
      };
      spendLimits.set(tenantId, updated);
      return json(updated);
    }
    if (action === "budget-alerts") {
      if (method === "GET") {
        const denied = deny(role, "read_only");
        if (denied) return denied;
        if (!tenant) return json({ error: "not_found" }, 404);
        return json(budgetAlerts.get(tenantId) ?? defaultAlerts(tenantId));
      }
      if (method === "PUT") {
        const denied = deny(role, "tenants");
        if (denied) return denied;
        if (!tenant) return json({ error: "not_found" }, 404);
        const current = budgetAlerts.get(tenantId) ?? defaultAlerts(tenantId);
        const amounts = Array.isArray(body.alert_amounts_usd)
          ? (body.alert_amounts_usd as string[])
          : [];
        const updated = {
          ...current,
          alerts: amounts.map((amount) => ({ amount_usd: String(amount), active: true })),
          updated_at: now(),
        };
        budgetAlerts.set(tenantId, updated);
        return json(updated);
      }
    }
    if (action === "budget-alerts/history" && method === "GET") {
      const denied = deny(role, "read_only");
      if (denied) return denied;
      if (!tenant) return json({ error: "not_found" }, 404);
      return json({ items: alertHistory.get(tenantId) ?? [] });
    }
    if (action === "keys") {
      if (method === "GET") {
        const denied = deny(role, "read_only");
        if (denied) return denied;
        if (!tenant) return json({ error: "not_found" }, 404);
        return json({
          keys: tenantKeys.get(tenantId) ?? [],
          next_cursor: null,
        });
      }
      if (method === "POST") {
        const denied = deny(role, "tenants");
        if (denied) return denied;
        if (!tenant) return json({ error: "not_found" }, 404);
        const id = nextId("70000000");
        const key = {
          id,
          principal_id: nextId("80000000"),
          role: "tenant_admin",
          scopes: Array.isArray(body.scopes) ? body.scopes : [],
          expires_at: body.expires_at ?? null,
          revoked_at: null,
          created_at: now(),
          last_used_at: null,
          ...privacyExtras(),
        };
        const list = tenantKeys.get(tenantId) ?? [];
        list.push(key);
        tenantKeys.set(tenantId, list);
        return json({ id, key: "placeholder-tenant-api-key" });
      }
    }
    if (action === "suspend" && method === "POST") {
      const denied = deny(role, "tenants");
      if (denied) return denied;
      if (!tenant) return json({ error: "not_found" }, 404);
      tenant.state = "suspended";
      tenant.updated_at = now();
      return json({ ...tenant, ...privacyExtras(false), name: tenant.name });
    }
    if (action === "activate" && method === "POST") {
      const denied = deny(role, "tenants");
      if (denied) return denied;
      if (!tenant) return json({ error: "not_found" }, 404);
      tenant.state = "active";
      tenant.updated_at = now();
      return json({ ...tenant, ...privacyExtras(false), name: tenant.name });
    }
    if (action === "approve" && method === "POST") {
      const denied = deny(role, "tenants");
      if (denied) return denied;
      if (!tenant) return json({ error: "not_found" }, 404);
      if (tenant.state !== "pending") return json({ error: "conflict" }, 409);
      tenant.state = "active";
      tenant.updated_at = now();
      return json({ ...tenant, ...privacyExtras(false), name: tenant.name });
    }
    if (action === "reject" && method === "POST") {
      const denied = deny(role, "tenants");
      if (denied) return denied;
      if (!tenant) return json({ error: "not_found" }, 404);
      if (tenant.state !== "pending") return json({ error: "conflict" }, 409);
      tenant.state = "rejected";
      tenant.updated_at = now();
      return json({ ...tenant, ...privacyExtras(false), name: tenant.name });
    }
    if (!action) {
      if (method === "GET") {
        const denied = deny(role, "read_only");
        if (denied) return denied;
        if (!tenant) return json({ error: "not_found" }, 404);
        return json({ ...tenant, ...privacyExtras(false), name: tenant.name });
      }
      if (method === "PATCH") {
        const denied = deny(role, "tenants");
        if (denied) return denied;
        if (!tenant) return json({ error: "not_found" }, 404);
        if (typeof body.name === "string") tenant.name = body.name;
        if (typeof body.state === "string") tenant.state = body.state;
        tenant.updated_at = now();
        return json({ ...tenant, ...privacyExtras(false), name: tenant.name });
      }
      if (method === "DELETE") {
        const denied = deny(role, "tenants");
        if (denied) return denied;
        if (!tenant) return json({ error: "not_found" }, 404);
        tenant.state = "deleting";
        tenant.updated_at = now();
        return json({ ...tenant, ...privacyExtras(false), name: tenant.name });
      }
    }
  }

  if (path === "/v1/admin/tenant-invites" && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    return json({
      invites: invites.map((invite) => ({ ...invite, ...privacyExtras() })),
      next_cursor: null,
    });
  }
  if (path === "/v1/admin/tenant-invites" && method === "POST") {
    const denied = deny(role, "tenants");
    if (denied) return denied;
    const invite: Invite = {
      id: nextId("20000000"),
      status: "pending",
      preset_limits: (body.limits as Record<string, number> | undefined) ?? {},
      preset_spend_limit_usd:
        body.spend_limit_usd === undefined || body.spend_limit_usd === null
          ? null
          : String(body.spend_limit_usd),
      preset_markup_bps:
        typeof body.markup_bps === "number" ? body.markup_bps : null,
      preset_compliance_level:
        typeof body.compliance_level === "string" ? body.compliance_level : null,
      created_at: now(),
      expires_at: "2026-03-08T00:00:00Z",
      consumed_at: null,
      consumed_tenant_id: null,
      revoked_at: null,
    };
    invites.unshift(invite);
    return json({
      invite: { ...invite, ...privacyExtras() },
      token: "placeholder-tenant-invite-token",
    });
  }
  const inviteMatch = /^\/v1\/admin\/tenant-invites\/([^/]+)$/.exec(path);
  if (inviteMatch && method === "DELETE") {
    const denied = deny(role, "tenants");
    if (denied) return denied;
    const invite = invites.find((entry) => entry.id === inviteMatch[1]);
    if (!invite) return json({ error: "not_found" }, 404);
    invite.status = "revoked";
    invite.revoked_at = now();
    return json({ ...invite, ...privacyExtras() });
  }

  if (path === "/v1/admin/spend-defaults" && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    return json({ ...defaults, ...privacyExtras() });
  }
  if (path === "/v1/admin/spend-defaults" && method === "PUT") {
    const denied = deny(role, "tenants");
    if (denied) return denied;
    defaults.admin_limit_usd =
      body.admin_limit_usd === null || body.admin_limit_usd === undefined
        ? null
        : String(body.admin_limit_usd);
    defaults.tenant_limit_usd =
      body.tenant_limit_usd === null || body.tenant_limit_usd === undefined
        ? null
        : String(body.tenant_limit_usd);
    defaults.period_unit = (body.period_unit as typeof defaults.period_unit) ?? defaults.period_unit;
    defaults.period_length = Number(body.period_length ?? defaults.period_length);
    if (typeof body.period_start_date === "string" && body.period_start_date) {
      defaults.period_start_date = body.period_start_date;
    }
    if (Array.isArray(body.alert_amounts_usd)) {
      defaults.alert_amounts_usd = (body.alert_amounts_usd as unknown[]).map(String);
    }
    defaults.updated_at = now();
    if (body.apply_to_existing) {
      for (const tenant of tenants) {
        const spend = defaultSpend(tenant.id);
        spendLimits.set(tenant.id, spend);
        const alerts = defaultAlerts(tenant.id);
        budgetAlerts.set(tenant.id, alerts);
      }
    }
    return json({ ...defaults, ...privacyExtras() });
  }

  if (path === "/v1/admin/email/stats" && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    const tenantFilterValue = query.get("tenant_id");
    const typeFilter = query.get("message_type");
    const rows = [
      {
        message_type: "verification",
        tenant_id: IDS.tenant,
        total: 5,
        pending: 1,
        sent: 3,
        failed: 1,
        blocked: 1,
        attempts: 6,
        bounced: 1,
        complained: 0,
        cost_usd: "0.1200",
        ...privacyExtras(),
      },
      {
        message_type: "budget_alert",
        tenant_id: null,
        total: 2,
        pending: 0,
        sent: 2,
        failed: 0,
        blocked: 0,
        attempts: 2,
        bounced: 0,
        complained: 1,
        cost_usd: "0.0300",
        ...privacyExtras(),
      },
    ].filter(
      (row) =>
        (!tenantFilterValue || row.tenant_id === tenantFilterValue) &&
        (!typeFilter || row.message_type === typeFilter),
    );
    return json({
      configured: true,
      backend: "ses",
      rows,
      ...privacyExtras(),
    });
  }
  if (path === "/v1/admin/email/suppressions" && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    return json({ suppressions });
  }
  const suppressionMatch = /^\/v1\/admin\/email\/suppressions\/(.+)$/.exec(path);
  if (suppressionMatch && method === "DELETE") {
    const denied = deny(role, "settings");
    if (denied) return denied;
    const hash = decodeURIComponent(suppressionMatch[1]);
    const entry = suppressions.find((item) => item.address_hash === hash);
    if (!entry || entry.cleared_at) return json({ error: "not_found" }, 404);
    entry.cleared_at = now();
    entry.updated_at = now();
    return json({ deleted: true });
  }

  if (path === "/v1/admin/apps" && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    const tenantFilterValue = query.get("tenant_id");
    return json({
      apps: apps
        .filter((app) => !tenantFilterValue || app.tenant_id === tenantFilterValue)
        .map((app) => ({ ...app, ...privacyExtras() })),
      next_cursor: null,
    });
  }
  if (path === "/v1/admin/apps" && method === "POST") {
    const denied = deny(role, "tenants");
    if (denied) return denied;
    const tenantId = String(body.tenant_id ?? "");
    if (!findTenant(tenantId)) return json({ error: "not_found" }, 404);
    const id = nextId("30000000");
    const principalId = nextId("40000000");
    apps.push({
      id,
      tenant_id: tenantId,
      principal_id: principalId,
      created_at: now(),
    });
    appKeys.set(id, []);
    destinations.set(id, []);
    speakerSources.set(id, []);
    return json({ id, principal_id: principalId });
  }
  const appMatch = /^\/v1\/admin\/apps\/([^/]+)(?:\/(keys|destinations|speaker-sources)(?:\/(.+))?)?$/.exec(path);
  if (appMatch) {
    const appId = decodeURIComponent(appMatch[1]);
    const action = appMatch[2] ?? "";
    const name = appMatch[3] ? decodeURIComponent(appMatch[3]) : "";
    const app = apps.find((entry) => entry.id === appId);
    if (action === "keys") {
      if (method === "GET") {
        const denied = deny(role, "read_only");
        if (denied) return denied;
        if (!app) return json({ error: "not_found" }, 404);
        return json({ keys: appKeys.get(appId) ?? [], next_cursor: null });
      }
      if (method === "POST") {
        const denied = deny(role, "tenants");
        if (denied) return denied;
        if (!app) return json({ error: "not_found" }, 404);
        const id = nextId("71000000");
        const key = {
          id,
          principal_id: app.principal_id,
          principal_kind: "app",
          role: String(body.role ?? "member"),
          scopes: Array.isArray(body.scopes) ? body.scopes : [],
          tenant_id: app.tenant_id,
          app_id: app.id,
          expires_at: body.expires_at ?? null,
          revoked_at: null,
          created_at: now(),
          last_used_at: null,
          ...privacyExtras(),
        };
        const list = appKeys.get(appId) ?? [];
        list.push(key);
        appKeys.set(appId, list);
        return json({ id, key: "placeholder-app-api-key" });
      }
    }
    if (action === "destinations") {
      if (method === "GET") {
        const denied = deny(role, "read_only");
        if (denied) return denied;
        if (!app) return json({ error: "not_found" }, 404);
        return json({
          destinations: (destinations.get(appId) ?? []).map((item) => ({
            ...privacyExtras(false),
            ...item,
          })),
          next_cursor: null,
        });
      }
      if (method === "POST") {
        const denied = deny(role, "settings");
        if (denied) return denied;
        if (!app) return json({ error: "not_found" }, 404);
        const list = destinations.get(appId) ?? [];
        const value = String(body.name ?? "");
        if (!list.some((item) => item.name === value)) list.push({ name: value });
        destinations.set(appId, list);
        return json({ allowed: true });
      }
      if (method === "DELETE" && name) {
        const denied = deny(role, "settings");
        if (denied) return denied;
        if (!app) return json({ error: "not_found" }, 404);
        const list = destinations.get(appId) ?? [];
        const index = list.findIndex((item) => item.name === name);
        if (index < 0) return json({ error: "not_found" }, 404);
        list.splice(index, 1);
        destinations.set(appId, list);
        return json({ deleted: true });
      }
    }
    if (action === "speaker-sources") {
      if (method === "GET") {
        const denied = deny(role, "read_only");
        if (denied) return denied;
        if (!app) return json({ error: "not_found" }, 404);
        return json({
          sources: (speakerSources.get(appId) ?? []).map((item) => ({
            ...privacyExtras(false),
            ...item,
          })),
          next_cursor: null,
        });
      }
      if (method === "POST") {
        const denied = deny(role, "settings");
        if (denied) return denied;
        if (!app) return json({ error: "not_found" }, 404);
        const list = speakerSources.get(appId) ?? [];
        const value = String(body.name ?? "");
        if (!list.some((item) => item.name === value)) list.push({ name: value });
        speakerSources.set(appId, list);
        return json({ allowed: true });
      }
      if (method === "DELETE" && name) {
        const denied = deny(role, "settings");
        if (denied) return denied;
        if (!app) return json({ error: "not_found" }, 404);
        const list = speakerSources.get(appId) ?? [];
        const index = list.findIndex((item) => item.name === name);
        if (index < 0) return json({ error: "not_found" }, 404);
        list.splice(index, 1);
        speakerSources.set(appId, list);
        return json({ deleted: true });
      }
    }
    if (!action) {
      if (method === "GET") {
        const denied = deny(role, "read_only");
        if (denied) return denied;
        if (!app) return json({ error: "not_found" }, 404);
        return json({ ...app, ...privacyExtras() });
      }
      if (method === "PATCH") {
        const denied = deny(role, "tenants");
        if (denied) return denied;
        if (!app) return json({ error: "not_found" }, 404);
        return json({ ...app, ...privacyExtras() });
      }
      if (method === "DELETE") {
        const denied = deny(role, "tenants");
        if (denied) return denied;
        const index = apps.findIndex((entry) => entry.id === appId);
        if (index < 0) return json({ error: "not_found" }, 404);
        apps.splice(index, 1);
        appKeys.delete(appId);
        destinations.delete(appId);
        speakerSources.delete(appId);
        return json({ deleted: true });
      }
    }
  }

  const keyRotateMatch = /^\/v1\/admin\/keys\/([^/]+)\/rotate$/.exec(path);
  if (keyRotateMatch && method === "POST") {
    const denied = deny(role, "tenants");
    if (denied) return denied;
    return json({ id: nextId("72000000"), key: "placeholder-rotated-api-key" });
  }
  const keyMatch = /^\/v1\/admin\/keys\/([^/]+)$/.exec(path);
  if (keyMatch && method === "DELETE") {
    const denied = deny(role, "tenants");
    if (denied) return denied;
    const keyId = keyMatch[1];
    for (const list of [...appKeys.values(), ...tenantKeys.values()]) {
      for (const key of list) {
        if (key.id === keyId) key.revoked_at = now();
      }
    }
    return json({ revoked: true });
  }

  if (path === "/v1/admin/quotas" && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    const tenantFilterValue = query.get("tenant_id");
    return json({
      policies: quotas
        .filter((policy) => !tenantFilterValue || policy.tenant_id === tenantFilterValue)
        .map((policy) => ({ ...policy, ...privacyExtras() })),
      next_cursor: null,
    });
  }
  if (path === "/v1/admin/quotas" && method === "POST") {
    const denied = deny(role, "tenants");
    if (denied) return denied;
    const id = nextId("73000000");
    quotas.push({
      id,
      tenant_id: String(body.tenant_id ?? ""),
      app_id: body.app_id ?? null,
      scope_kind: body.app_id ? "app" : "tenant",
      dimension: String(body.dimension ?? ""),
      limit_value: Number(body.limit_value ?? 0),
      created_at: now(),
      ...privacyExtras(),
    });
    return json({ id, updated: true });
  }
  const quotaMatch = /^\/v1\/admin\/quotas\/([^/]+)$/.exec(path);
  if (quotaMatch) {
    const policy = quotas.find((entry) => entry.id === quotaMatch[1]);
    if (method === "PATCH") {
      const denied = deny(role, "tenants");
      if (denied) return denied;
      if (!policy) return json({ error: "not_found" }, 404);
      policy.limit_value = Number(body.limit_value ?? policy.limit_value);
      return json(policy);
    }
    if (method === "DELETE") {
      const denied = deny(role, "tenants");
      if (denied) return denied;
      const index = quotas.findIndex((entry) => entry.id === quotaMatch[1]);
      if (index < 0) return json({ error: "not_found" }, 404);
      quotas.splice(index, 1);
      return json({ deleted: true });
    }
  }

  if (path === "/v1/admin/oauth-clients" && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    const tenantFilterValue = query.get("tenant_id");
    return json({
      clients: oauthClients.filter(
        (client) => !tenantFilterValue || client.tenant_id === tenantFilterValue,
      ),
    });
  }
  if (path === "/v1/admin/oauth-clients" && method === "POST") {
    const denied = deny(role, "tenants");
    if (denied) return denied;
    const owningApp = apps.find((entry) => entry.id === String(body.app_id ?? ""));
    const client = {
      id: nextId("74000000"),
      tenant_id: owningApp?.tenant_id ?? IDS.tenant,
      app_id: String(body.app_id ?? ""),
      name: SENTINELS.appName,
      client_type: String(body.client_type ?? "secret"),
      allowed_scopes: Array.isArray(body.allowed_scopes) ? body.allowed_scopes : [],
      allowed_algorithms: Array.isArray(body.allowed_algorithms) ? body.allowed_algorithms : [],
      jwks_url: body.jwks_url ?? null,
      workload_issuer: body.workload_issuer ?? null,
      workload_audience: body.workload_audience ?? null,
      workload_subject_patterns: Array.isArray(body.workload_subject_patterns)
        ? body.workload_subject_patterns
        : [],
      aws_role_arn: body.aws_role_arn ?? null,
      keys: [],
      registration_source: "management",
      registration_token_id: null,
      metadata_document_url: null,
      expires_at: null,
      last_used_at: null,
      created_at: now(),
      revoked_at: null,
      ...privacyExtras(),
    };
    oauthClients.push(client);
    return json({
      client,
      ...(body.client_type === "secret"
        ? { secret: "placeholder-oauth-client-secret" }
        : {}),
    });
  }
  const oauthRotateMatch = /^\/v1\/admin\/oauth-clients\/([^/]+)\/rotate$/.exec(path);
  if (oauthRotateMatch && method === "POST") {
    const denied = deny(role, "tenants");
    if (denied) return denied;
    const client = oauthClients.find((entry) => entry.id === oauthRotateMatch[1]);
    if (!client) return json({ error: "not_found" }, 404);
    return json({
      client,
      ...(client.client_type === "secret"
        ? { secret: "placeholder-rotated-oauth-secret" }
        : {}),
    });
  }
  const oauthMatch = /^\/v1\/admin\/oauth-clients\/([^/]+)$/.exec(path);
  if (oauthMatch && method === "DELETE") {
    const denied = deny(role, "tenants");
    if (denied) return denied;
    const client = oauthClients.find((entry) => entry.id === oauthMatch[1]);
    if (!client) return json({ error: "not_found" }, 404);
    client.revoked_at = now();
    return json({ revoked: true });
  }

  if (path === "/v1/admin/oidc-identities" && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    return json({ identities: oidcIdentities, next_cursor: null });
  }
  if (path === "/v1/admin/oidc-identities" && method === "POST") {
    const denied = deny(role, "settings");
    if (denied) return denied;
    const app = apps.find((entry) => entry.id === body.app_id);
    if (!app) return json({ error: "not_found" }, 404);
    const identity = {
      id: nextId("75000000"),
      app_id: app.id,
      principal_id: app.principal_id,
      tenant_id: app.tenant_id,
      issuer: String(body.issuer ?? ""),
      role: String(body.role ?? "member"),
      scopes: Array.isArray(body.scopes) ? body.scopes : [],
      disabled_at: null,
      created_at: now(),
      ...privacyExtras(),
    };
    oidcIdentities.push(identity);
    return json({ id: identity.id, principal_id: identity.principal_id });
  }
  const oidcMatch = /^\/v1\/admin\/oidc-identities\/([^/]+)$/.exec(path);
  if (oidcMatch) {
    const identity = oidcIdentities.find((entry) => entry.id === oidcMatch[1]);
    if (method === "PATCH") {
      const denied = deny(role, "settings");
      if (denied) return denied;
      if (!identity) return json({ error: "not_found" }, 404);
      if (typeof body.role === "string") identity.role = body.role;
      if (Array.isArray(body.scopes)) identity.scopes = body.scopes;
      if (typeof body.disabled === "boolean") {
        identity.disabled_at = body.disabled ? now() : null;
      }
      return json(identity);
    }
    if (method === "DELETE") {
      const denied = deny(role, "settings");
      if (denied) return denied;
      const index = oidcIdentities.findIndex((entry) => entry.id === oidcMatch[1]);
      if (index < 0) return json({ error: "not_found" }, 404);
      oidcIdentities.splice(index, 1);
      return json({ deleted: true });
    }
  }

  if (path === "/v1/admin/models" && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    return json({
      models: models.map((model) => ({ ...model, ...privacyExtras() })),
      next_cursor: null,
    });
  }
  const modelVersionsMatch = /^\/v1\/admin\/models\/([^/]+)\/versions$/.exec(path);
  if (modelVersionsMatch && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    const modelId = decodeURIComponent(modelVersionsMatch[1]);
    return json({
      versions: modelVersions.filter((version) => version.model_id === modelId),
    });
  }
  const modelPromoteMatch = /^\/v1\/admin\/models\/([^/]+)\/promote$/.exec(path);
  if (modelPromoteMatch && method === "POST") {
    const denied = deny(role, "settings");
    if (denied) return denied;
    const modelId = decodeURIComponent(modelPromoteMatch[1]);
    const manifest = String(body.manifest ?? "");
    if (!manifest.trim()) return json({ error: "bad_request" }, 400);
    if (manifest.includes("UNGATED")) return json({ error: "conflict" }, 409);
    const model = models.find((entry) => entry.model_id === modelId);
    if (!model) return json({ error: "not_found" }, 404);
    const versionMatch = /version\s*=\s*"([^"]+)"/.exec(manifest);
    const nextVersion = versionMatch?.[1] ?? "v4";
    const retiredVersion = model.active_version;
    const retiredChecksum = model.active_checksum;
    for (const version of modelVersions) {
      if (version.model_id === modelId && version.active) {
        version.active = false;
        version.retired_at = now();
      }
    }
    const newChecksum = "e".repeat(64);
    modelVersions.unshift({
      model_id: modelId,
      model_version: nextVersion,
      checksum: newChecksum,
      active: true,
      activated_at: now(),
      retired_at: null,
    });
    model.active_version = nextVersion;
    model.active_checksum = newChecksum;
    model.versions += 1;
    return json({
      model_id: modelId,
      active_version: nextVersion,
      active_checksum: newChecksum,
      retired_version: retiredVersion,
      retired_checksum: retiredChecksum,
    });
  }
  const modelRollbackMatch = /^\/v1\/admin\/models\/([^/]+)\/rollback$/.exec(path);
  if (modelRollbackMatch && method === "POST") {
    const denied = deny(role, "settings");
    if (denied) return denied;
    const modelId = decodeURIComponent(modelRollbackMatch[1]);
    const model = models.find((entry) => entry.model_id === modelId);
    if (!model) return json({ error: "not_found" }, 404);
    const retired = modelVersions.find(
      (version) => version.model_id === modelId && !version.active && version.retired_at,
    );
    if (!retired) return json({ error: "conflict" }, 409);
    const retiredVersion = model.active_version;
    const retiredChecksum = model.active_checksum;
    for (const version of modelVersions) {
      if (version.model_id === modelId && version.active) {
        version.active = false;
        version.retired_at = now();
      }
    }
    retired.active = true;
    retired.retired_at = null;
    retired.activated_at = now();
    model.active_version = retired.model_version;
    model.active_checksum = retired.checksum;
    return json({
      model_id: modelId,
      active_version: retired.model_version,
      active_checksum: retired.checksum,
      retired_version: retiredVersion,
      retired_checksum: retiredChecksum,
    });
  }
  const modelMatch = /^\/v1\/admin\/models\/([^/]+)$/.exec(path);
  if (modelMatch && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    const model = models.find(
      (entry) => entry.model_id === decodeURIComponent(modelMatch[1]),
    );
    if (!model) return json({ error: "not_found" }, 404);
    return json({ ...model, ...privacyExtras() });
  }

  if (path === "/v1/admin/model-evaluations" && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    const modelId = query.get("model_id");
    const version = query.get("model_version");
    return json({
      evaluations: evaluations.filter(
        (evaluation) =>
          (!modelId || evaluation.model_id === modelId) &&
          (!version || evaluation.model_version === version),
      ),
      next_cursor: null,
    });
  }
  if (path === "/v1/admin/model-shadows" && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    const modelId = query.get("model_id");
    const version = query.get("model_version");
    const outcome = query.get("outcome");
    return json({
      results: shadows.filter(
        (shadow) =>
          (!modelId || shadow.model_id === modelId) &&
          (!version || shadow.model_version === version) &&
          (!outcome || shadow.outcome === outcome),
      ),
      next_cursor: null,
    });
  }

  if (path === "/v1/admin/settings" && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    return json({
      version: settingsState.version,
      settings: settingsState.settings,
      locked: settingsLocked,
    });
  }
  if (path === "/v1/admin/settings/preview" && method === "POST") {
    const denied = deny(role, "settings");
    if (denied) return denied;
    const patch = (body.settings as Record<string, unknown> | undefined) ?? {};
    return json(previewValidation(patch));
  }
  if (path === "/v1/admin/settings" && method === "POST") {
    const denied = deny(role, "settings");
    if (denied) return denied;
    const expected = Number(body.expected_version);
    if (expected !== settingsState.version) {
      return json({ error: "conflict" }, 409);
    }
    if (typeof body.reason !== "string" || !body.reason.trim()) {
      return json({ error: "bad_request" }, 400);
    }
    const patch = (body.settings as Record<string, unknown> | undefined) ?? {};
    const validation = previewValidation(patch);
    if (!validation.valid) return json({ error: "bad_request", validation }, 400);
    if (
      (validation.dangerous.loosens_compliance ||
        validation.dangerous.shortens_audit_retention) &&
      role !== "owner"
    ) {
      return json({ error: "forbidden" }, 403);
    }
    const before = structuredClone(settingsState.settings);
    const after: Record<string, unknown> = { ...settingsState.settings };
    for (const [key, value] of Object.entries(patch)) {
      if (!isLocked(settingsLocked, key)) after[key] = value;
    }
    settingsState.version += 1;
    settingsState.settings = after;
    settingsState.history.unshift({
      version: settingsState.version,
      after: structuredClone(after),
      before: structuredClone(before),
      author: "owner-1",
      reason: body.reason.trim(),
      validation,
      restored_from: null,
      created_at: now(),
    });
    return json({
      version: settingsState.version,
      settings: after,
      validation,
      applied: true,
      apply_error: null,
    });
  }
  if (path === "/v1/admin/settings/status" && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    return json({
      applied_version: settingsState.version,
      nodes: [
        {
          node_id: "api-1",
          role: "api+worker",
          applied_version: settingsState.version,
          last_good_version: settingsState.version,
          last_error: null,
          reported_at: now(),
        },
      ],
      alerts: [],
    });
  }
  if (path === "/v1/admin/settings/history" && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    const limit = Number(query.get("limit") ?? 20);
    const before = query.get("before");
    let rows = settingsState.history;
    if (before) {
      const beforeNumber = Number(before);
      rows = rows.filter((row) => row.version < beforeNumber);
    }
    const page = rows.slice(0, limit);
    const nextCursor = rows.length > limit ? page[page.length - 1]?.version ?? null : null;
    return json({ versions: page, next_cursor: nextCursor });
  }
  const historyMatch = /^\/v1\/admin\/settings\/history\/(\d+)$/.exec(path);
  if (historyMatch && method === "GET") {
    const denied = deny(role, "read_only");
    if (denied) return denied;
    const version = Number(historyMatch[1]);
    const record = settingsState.history.find((entry) => entry.version === version);
    if (!record) return json({ error: "not_found" }, 404);
    return json(record);
  }
  const restoreMatch = /^\/v1\/admin\/settings\/restore\/(\d+)$/.exec(path);
  if (restoreMatch && method === "POST") {
    const denied = deny(role, "settings");
    if (denied) return denied;
    const version = Number(restoreMatch[1]);
    const old = settingsState.history.find((entry) => entry.version === version);
    if (!old) return json({ error: "not_found" }, 404);
    const expected = Number(body.expected_version);
    if (expected !== settingsState.version) return json({ error: "conflict" }, 409);
    if (typeof body.reason !== "string" || !body.reason.trim()) {
      return json({ error: "bad_request" }, 400);
    }
    const before = structuredClone(settingsState.settings);
    const after = structuredClone(old.after as Record<string, unknown>);
    const dangerous = dangerousChanges(before, after);
    if ((dangerous.loosens_compliance || dangerous.shortens_audit_retention) && role !== "owner") {
      return json({ error: "forbidden" }, 403);
    }
    settingsState.version += 1;
    settingsState.settings = after;
    const validation = previewValidation({});
    settingsState.history.unshift({
      version: settingsState.version,
      after: structuredClone(after),
      before,
      author: "owner-1",
      reason: body.reason.trim(),
      validation,
      restored_from: version,
      created_at: now(),
    });
    return json({
      version: settingsState.version,
      settings: after,
      validation,
      applied: true,
      apply_error: null,
    });
  }

  if (path === "/v1/admin/credentials" && method === "GET") {
    const denied = deny(role, "full");
    if (denied) return denied;
    return json({ credentials, next_cursor: null });
  }
  if (path === "/v1/admin/credentials" && method === "POST") {
    const denied = deny(role, "full");
    if (denied) return denied;
    nextCredentialCounter += 1;
    const id = nextId("76000000");
    credentials.push({
      id,
      app_id: null,
      created_at: now(),
      expires_at: body.expires_at ?? null,
      last_used_at: null,
      principal_id: nextId("81000000"),
      principal_kind: "sysadmin",
      revoked_at: null,
      role: "sysadmin",
      scopes: Array.isArray(body.scopes) ? body.scopes : [],
      tenant_id: null,
      ...privacyExtras(),
    });
    return json({ id, key: "placeholder-admin-credential-secret" });
  }
  const credRotateMatch = /^\/v1\/admin\/credentials\/([^/]+)\/rotate$/.exec(path);
  if (credRotateMatch && method === "POST") {
    const denied = deny(role, "full");
    if (denied) return denied;
    const existing = credentials.find((entry) => entry.id === credRotateMatch[1]);
    if (!existing) return json({ error: "not_found" }, 404);
    return json({ id: nextId("77000000"), key: "placeholder-rotated-admin-secret" });
  }
  const credMatch = /^\/v1\/admin\/credentials\/([^/]+)$/.exec(path);
  if (credMatch) {
    const denied = deny(role, "full");
    if (denied) return denied;
    const credential = credentials.find((entry) => entry.id === credMatch[1]);
    if (!credential) return json({ error: "not_found" }, 404);
    if (method === "PATCH") {
      if (Array.isArray(body.scopes)) credential.scopes = body.scopes;
      if (typeof body.expires_at === "string") credential.expires_at = body.expires_at;
      return json(credential);
    }
    if (method === "DELETE") {
      credential.revoked_at = now();
      return json({ revoked: true });
    }
  }

  return null;
}
