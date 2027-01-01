import { randomBytes, randomUUID } from "node:crypto";

interface MockApp {
  id: string;
  tenant_id: string;
  name: string;
  principal_id: string;
  version: number;
  created_at: string;
  updated_at: string;
}

interface MockKey {
  id: string;
  principal_id: string;
  role: string;
  scopes: string[];
  expires_at: string | null;
  revoked_at: string | null;
  created_at: string;
  last_used_at: string | null;
}

interface MockOAuthClient {
  id: string;
  tenant_id: string;
  app_id: string;
  name: string;
  client_type: "secret" | "private_key_jwt" | "workload" | "aws_role";
  allowed_scopes: string[];
  allowed_algorithms: string[];
  jwks_url: string | null;
  workload_issuer: string | null;
  workload_audience: string | null;
  workload_subject_patterns: string[];
  aws_role_arn: string | null;
  keys: Array<{
    id: string;
    kid: string;
    alg: string;
    jwk: Record<string, unknown>;
    expires_at: string | null;
    revoked_at: string | null;
    created_at: string;
  }>;
  registration_source: "management" | "rfc7591" | "metadata_document";
  registration_token_id: string | null;
  metadata_document_url: string | null;
  expires_at: string | null;
  last_used_at: string | null;
  created_at: string;
  revoked_at: string | null;
}

interface MockRegToken {
  id: string;
  app_id: string;
  name: string;
  allowed_scopes: string[];
  allowed_client_types: Array<"secret" | "private_key_jwt" | "workload" | "aws_role">;
  expires_at: string;
  max_uses: number;
  uses_count: number;
  created_at: string;
  last_used_at: string | null;
  revoked_at: string | null;
  expired: boolean;
}

interface MockContact {
  id: string;
  purpose: "billing" | "security" | "general";
  address: string;
  verified: boolean;
  verified_at: string | null;
  created_at: string;
  updated_at: string;
  deleted?: boolean;
  resendCount?: number;
}

interface MockPreferences {
  budget_alert: boolean;
  credential_created: boolean;
  credential_expiring: boolean;
}

interface MockTenant {
  apps: Map<string, MockApp>;
  keys: Map<string, MockKey[]>;
  clients: Map<string, MockOAuthClient[]>;
  regTokens: Map<string, MockRegToken[]>;
  contacts: MockContact[];
  preferences: Map<string, MockPreferences>;
  alerts: string[];
  tenantLimit: string | null;
}

interface MockMessage {
  recipient: string;
  type: "signup" | "verify_email" | "contact" | "team_invite";
  token: string;
  message_type: string;
}

interface MockState {
  tenants: Map<string, MockTenant>;
  tenantNames: Map<string, string>;
  credentialTenants: Map<string, string>;
  signups: Map<string, { email: string; tenantName: string; tenantId: string; credentialKey: string }>;
  contactTokens: Map<string, { tenantId: string; contactId: string }>;
  messages: MockMessage[];
  dollarsEnabled: boolean;
  counter: number;
  appKeys: Map<string, { tenantId: string; appId: string }>;
}

function now(): string {
  return new Date().toISOString();
}

function freshTenant(): MockTenant {
  return {
    apps: new Map(),
    keys: new Map(),
    clients: new Map(),
    regTokens: new Map(),
    contacts: [],
    preferences: new Map(),
    alerts: ["5", "10", "75"],
    tenantLimit: "50.00",
  };
}

function freshState(): MockState {
  const tenants = new Map<string, MockTenant>([
    ["tenant-a", freshTenant()],
    ["tenant-b", freshTenant()],
  ]);
  return {
    tenants,
    tenantNames: new Map([
      ["tenant-a", "Team A"],
      ["tenant-b", "Team B"],
    ]),
    credentialTenants: new Map([
      ["tenant-credential-a-placeholder", "tenant-a"],
      ["tenant-credential-b-placeholder", "tenant-b"],
    ]),
    signups: new Map(),
    contactTokens: new Map(),
    messages: [],
    dollarsEnabled: true,
    counter: 0,
    appKeys: new Map(),
  };
}

let state = freshState();

function nextId(prefix: string): string {
  state.counter += 1;
  return `${prefix}-${state.counter}-${randomUUID()}`;
}

function randomSecret(prefix: string): string {
  return `${prefix}${randomBytes(16).toString("hex")}`;
}

function json(body: unknown, status = 200, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json", "cache-control": "no-store", ...headers },
  });
}

function error(status: number, code: string, message = code): Response {
  return json({ error: code, message }, status);
}

function bearer(request: Request): string {
  const header = request.headers.get("authorization") ?? "";
  return header.startsWith("Bearer ") ? header.slice(7) : "";
}

function tenantIdFor(request: Request): string | null {
  const token = bearer(request);
  if (!token) return null;
  const direct = state.credentialTenants.get(token);
  if (direct) return direct;
  const appKey = state.appKeys.get(token);
  return appKey?.tenantId ?? null;
}

function requireTenant(request: Request): string | Response {
  const tenantId = tenantIdFor(request);
  if (!tenantId) return error(401, "unauthorized");
  if (!state.tenants.has(tenantId)) return error(403, "forbidden");
  return tenantId;
}

function tenantFor(tenantId: string): MockTenant {
  let tenant = state.tenants.get(tenantId);
  if (!tenant) {
    tenant = freshTenant();
    state.tenants.set(tenantId, tenant);
  }
  return tenant;
}

async function readJson(request: Request): Promise<Record<string, unknown>> {
  const text = await request.text();
  if (!text) return {};
  try {
    return JSON.parse(text) as Record<string, unknown>;
  } catch {
    return {};
  }
}

function spendInfo(tenantId: string) {
  const tenant = tenantFor(tenantId);
  const adminLimit = "100.00";
  const tenantLimit = tenant.tenantLimit;
  const effective =
    tenantLimit === null
      ? adminLimit
      : Math.min(Number(adminLimit), Number(tenantLimit)).toFixed(2);
  return {
    tenant_id: tenantId,
    admin_limit_usd: adminLimit,
    tenant_limit_usd: tenantLimit,
    effective_limit_usd: effective,
    current_spend_usd: "12.50",
    reserved_spend_usd: "1.25",
    period: {
      length: 1,
      unit: "month",
      start_date: "2026-12-01",
      period_start: "2026-12-01T00:00:00Z",
      next_reset_at: "2027-01-01T00:00:00Z",
    },
    pending_period: null,
    updated_at: "2026-12-31T00:00:00Z",
  };
}

function alertsInfo(tenantId: string) {
  const info = spendInfo(tenantId);
  const tenant = tenantFor(tenantId);
  const effective =
    info.effective_limit_usd === null
      ? null
      : Number(info.effective_limit_usd);
  return {
    ...info,
    alerts: tenant.alerts.map((amount_usd) => ({
      amount_usd,
      active: effective === null ? true : Number(amount_usd) <= effective,
    })),
  };
}

function contactInfo(contact: MockContact) {
  return {
    id: contact.id,
    purpose: contact.purpose,
    address: contact.address,
    verified: contact.verified,
    verified_at: contact.verified_at,
    created_at: contact.created_at,
    updated_at: contact.updated_at,
  };
}

function appInfo(app: MockApp): MockApp {
  return { ...app };
}

function keyInfo(key: MockKey): MockKey {
  return { ...key, scopes: [...key.scopes] };
}

function clientInfo(client: MockOAuthClient): MockOAuthClient {
  return {
    ...client,
    allowed_scopes: [...client.allowed_scopes],
    allowed_algorithms: [...client.allowed_algorithms],
    workload_subject_patterns: [...client.workload_subject_patterns],
    keys: client.keys.map((key) => ({ ...key })),
  };
}

function reportRows(tenantId: string, kind: "usage" | "costs", groupBy: string[]) {
  const appId = "11111111-1111-4111-8111-111111111111";
  const base = {
    bucket_start: "2026-12-30T00:00:00Z",
    app_id: groupBy.includes("app") || groupBy.length === 1 ? appId : appId,
    user_id: "22222222-2222-4222-8222-222222222222",
    user_reference: "user-ref-1",
    recording_id: "33333333-3333-4333-8333-333333333333",
    resource_type: kind === "usage" ? "audio_seconds" : "gpu",
    quantity: kind === "usage" ? 12.5 : "5.0",
    adjustments_count: 0,
    latest_recorded_at: "2026-12-30T01:00:00Z",
  };
  if (kind === "usage") {
    return [
      {
        ...base,
        adjustment_quantity: 0,
        estimated: false,
      },
    ];
  }
  return [
    {
      ...base,
      amount_usd: "3.25",
      adjustments_usd: "0",
      provisional: false,
      unpriced: false,
    },
  ];
}

function jsonReport(
  tenantId: string,
  kind: "usage" | "costs",
  url: URL,
  format: string | null,
): Response {
  const groupBy = (url.searchParams.get("group_by") ?? "time")
    .split(",")
    .map((part) => part.trim())
    .filter(Boolean);
  const step = url.searchParams.get("step") ?? "day";
  const rows = reportRows(tenantId, kind, groupBy);
  if (format === "csv") {
    const header =
      kind === "usage"
        ? "bucket_start,app_id,user_id,user_reference,recording_id,resource_type,quantity,adjustment_quantity,adjustments_count,estimated,latest_recorded_at"
        : "bucket_start,app_id,user_id,user_reference,recording_id,resource_type,quantity,amount_usd,adjustments_usd,adjustments_count,provisional,unpriced,latest_recorded_at";
    const line =
      kind === "usage"
        ? `2026-12-30T00:00:00Z,11111111-1111-4111-8111-111111111111,22222222-2222-4222-8222-222222222222,user-ref-1,33333333-3333-4333-8333-333333333333,audio_seconds,12.5,0,0,false,2026-12-30T01:00:00Z`
        : `2026-12-30T00:00:00Z,11111111-1111-4111-8111-111111111111,22222222-2222-4222-8222-222222222222,user-ref-1,33333333-3333-4333-8333-333333333333,gpu,5.0,3.25,0,0,false,false,2026-12-30T01:00:00Z`;
    void tenantId;
    return new Response(`${header}\n${line}\n`, {
      status: 200,
      headers: {
        "content-type": "text/csv; charset=utf-8",
        "content-disposition": `attachment; filename="${kind}.csv"`,
        "cache-control": "no-store",
      },
    });
  }
  return json({
    rows,
    next_cursor: null,
    group_by: groupBy,
    step,
    dollars_enabled: state.dollarsEnabled,
  });
}

function transcriptResult() {
  return {
    status: "final",
    language: "en",
    utterances: [
      {
        id: "utt-1",
        start_ms: 0,
        end_ms: 2000,
        text: "Hello from the quick start sample.",
        speaker: { id: "spk-1", external_id: null, name: "Speaker 1" },
        words: [],
        agreement_score: null,
        confidence_score: null,
        flagged_for_review: false,
        flag_reasons: [],
        contested_spans: [],
      },
    ],
    model_provenance: [],
  };
}

const mockAppJobs = new Map<string, { audioId: string; result: unknown }>();

const server = Bun.serve({
  port: Number(process.env.SAP_MOCK_PORT ?? 3099),
  hostname: "127.0.0.1",
  async fetch(request) {
    const url = new URL(request.url);
    const method = request.method.toUpperCase();
    const path = url.pathname;

    if (path === "/health") return new Response("ok");
    if (path === "/__test/reset" && method === "POST") {
      state = freshState();
      mockAppJobs.clear();
      return json({ ok: true });
    }
    if (path === "/__test/config" && method === "POST") {
      const body = await readJson(request);
      if (typeof body.dollarsEnabled === "boolean") {
        state.dollarsEnabled = body.dollarsEnabled;
      }
      return json({ ok: true });
    }
    if (path === "/__test/token" && method === "GET") {
      const recipient = (url.searchParams.get("recipient") ?? "").toLowerCase();
      const type = url.searchParams.get("type") ?? "";
      const match = [...state.messages]
        .reverse()
        .find(
          (message) =>
            message.recipient.toLowerCase() === recipient &&
            (!type || message.type === type),
        );
      if (!match) return json({ error: "not found" }, 404);
      return json({ token: match.token, type: match.type });
    }

    // Public unsigned endpoints.
    if (path === "/v1/signup" && method === "GET") {
      return json({ mode: "open", invite_required: false });
    }
    if (path === "/v1/signup" && method === "POST") {
      const body = await readJson(request);
      const email = String(body.email ?? "").toLowerCase();
      const tenantName = String(body.tenant_name ?? "Signup Team");
      const token = randomSecret("sv_");
      const tenantId = `tenant-signup-${state.tenants.size}`;
      const credentialKey = randomSecret("sapk_");
      state.tenants.set(tenantId, freshTenant());
      state.tenantNames.set(tenantId, tenantName);
      state.signups.set(token, { email, tenantName, tenantId, credentialKey });
      state.credentialTenants.set(credentialKey, tenantId);
      state.messages.push({
        recipient: email,
        type: "signup",
        token,
        message_type: "verify_email",
      });
      return json({ accepted: true }, 202);
    }
    if (path === "/v1/signup/recover" && method === "POST") {
      await readJson(request);
      return json({ accepted: true }, 202);
    }
    if (path === "/v1/email/verifications/confirm" && method === "POST") {
      const body = await readJson(request);
      const token = String(body.token ?? "");
      const signup = state.signups.get(token);
      if (signup) {
        return json({
          verified: true,
          purpose: "signup",
          tenant_id: signup.tenantId,
          contact_id: null,
          signup_status: "active",
          credential: {
            tenant_id: signup.tenantId,
            id: `key-${signup.tenantId}`,
            principal_id: `principal-${signup.tenantId}`,
            key: signup.credentialKey,
            scopes: [
              "apps:manage",
              "clients:manage",
              "usage:read",
              "limits:manage",
              "contacts:manage",
              "messages:send",
              "audio:write",
              "jobs:read",
            ],
          },
        });
      }
      const contact = state.contactTokens.get(token);
      if (contact) {
        const tenant = tenantFor(contact.tenantId);
        const found = tenant.contacts.find((item) => item.id === contact.contactId);
        if (found) {
          found.verified = true;
          found.verified_at = now();
          found.updated_at = now();
        }
        return json({
          verified: true,
          purpose: "contact",
          tenant_id: contact.tenantId,
          contact_id: contact.contactId,
          signup_status: null,
          credential: null,
        });
      }
      return error(400, "invalid_token", "invalid or expired verification link");
    }
    if (path === "/v1/email/unsubscribe" && method === "POST") {
      await readJson(request);
      return json({ unsubscribed: true });
    }

    // Authenticated panel endpoints.
    const authTenant = requireTenant(request);
    if (authTenant instanceof Response) return authTenant;
    const tenantId = authTenant;
    const tenant = tenantFor(tenantId);

    if (path === "/v1/email/messages" && method === "POST") {
      const body = await readJson(request);
      const recipient = String(body.recipient ?? "").toLowerCase();
      const messageType = String(body.message_type ?? "");
      const token = typeof body.token === "string" ? body.token : "";
      state.messages.push({
        recipient,
        type:
          messageType === "team_invite"
            ? "team_invite"
            : "verify_email",
        token,
        message_type: messageType,
      });
      return json({ accepted: true, expires_in_seconds: null }, 202);
    }

    // Apps CRUD.
    if (path === "/v1/apps" && method === "GET") {
      const items = [...tenant.apps.values()].reverse().map(appInfo);
      return json({ items, next_cursor: null });
    }
    if (path === "/v1/apps" && method === "POST") {
      const body = await readJson(request);
      if (typeof body.name !== "string" || !body.name.trim()) {
        return error(400, "invalid_request", "name is required");
      }
      const app: MockApp = {
        id: randomUUID(),
        tenant_id: tenantId,
        name: body.name.trim(),
        principal_id: randomUUID(),
        version: 1,
        created_at: now(),
        updated_at: now(),
      };
      tenant.apps.set(app.id, app);
      tenant.keys.set(app.id, []);
      tenant.clients.set(app.id, []);
      tenant.regTokens.set(app.id, []);
      return json(appInfo(app));
    }

    const appMatch = path.match(/^\/v1\/apps\/([^/]+)$/);
    if (appMatch) {
      const appId = decodeURIComponent(appMatch[1]!);
      const app = tenant.apps.get(appId);
      if (method === "GET") {
        return app ? json(appInfo(app)) : error(404, "not_found", "app not found");
      }
      if (method === "PATCH") {
        if (!app) return error(404, "not_found", "app not found");
        const body = await readJson(request);
        if (
          typeof body.expected_version === "number" &&
          body.expected_version !== app.version
        ) {
          return error(409, "conflict", "app version conflict");
        }
        if (typeof body.name === "string" && body.name.trim()) {
          app.name = body.name.trim();
          app.version += 1;
          app.updated_at = now();
        }
        return json(appInfo(app));
      }
      if (method === "DELETE") {
        if (!app) return error(404, "not_found", "app not found");
        const body = await readJson(request);
        if (body.confirm !== appId) {
          return error(400, "invalid_request", "confirmation does not match");
        }
        const impact = deletionImpact(app);
        tenant.apps.delete(appId);
        tenant.keys.delete(appId);
        tenant.clients.delete(appId);
        tenant.regTokens.delete(appId);
        return json({ deleted: true, impact });
      }
    }

    const impactMatch = path.match(/^\/v1\/apps\/([^/]+)\/deletion-impact$/);
    if (impactMatch && method === "GET") {
      const app = tenant.apps.get(decodeURIComponent(impactMatch[1]!));
      if (!app) return error(404, "not_found", "app not found");
      return json(deletionImpact(app));
    }

    // API keys.
    const keysMatch = path.match(/^\/v1\/apps\/([^/]+)\/keys(?:\/([^/]+))?(?:\/(rotate))?$/);
    if (keysMatch) {
      const appId = decodeURIComponent(keysMatch[1]!);
      const keyId = keysMatch[2] ? decodeURIComponent(keysMatch[2]) : null;
      const isRotate = keysMatch[3] === "rotate";
      const app = tenant.apps.get(appId);
      if (!app) return error(404, "not_found", "app not found");
      const keys = tenant.keys.get(appId) ?? [];
      if (!keyId && method === "GET") {
        return json({ items: keys.map(keyInfo), next_cursor: null });
      }
      if (!keyId && method === "POST") {
        const body = await readJson(request);
        const role = String(body.role ?? "member");
        if (role !== "member" && role !== "viewer") {
          return error(400, "invalid_request", "invalid role");
        }
        const scopes = Array.isArray(body.scopes) ? body.scopes.map(String) : [];
        const secret = randomSecret("sapk_");
        const key: MockKey = {
          id: randomUUID(),
          principal_id: app.principal_id,
          role,
          scopes: role === "viewer" ? [] : scopes,
          expires_at: typeof body.expires_at === "string" ? body.expires_at : null,
          revoked_at: null,
          created_at: now(),
          last_used_at: null,
        };
        keys.push(key);
        tenant.keys.set(appId, keys);
        state.appKeys.set(secret, { tenantId, appId });
        state.credentialTenants.set(secret, tenantId);
        return json({ id: key.id, key: secret });
      }
      const key = keys.find((item) => item.id === keyId);
      if (!key) return error(404, "not_found", "key not found");
      if (keyId && !isRotate && method === "GET") return json(keyInfo(key));
      if (keyId && !isRotate && method === "DELETE") {
        key.revoked_at = now();
        return json({ revoked: true });
      }
      if (keyId && isRotate && method === "POST") {
        const secret = randomSecret("sapk_");
        const newKey: MockKey = {
          ...key,
          id: randomUUID(),
          revoked_at: null,
          created_at: now(),
          last_used_at: null,
        };
        keys.push(newKey);
        state.appKeys.set(secret, { tenantId, appId });
        state.credentialTenants.set(secret, tenantId);
        return json({ id: newKey.id, key: secret });
      }
    }

    // OAuth clients.
    const oauthMatch = path.match(
      /^\/v1\/apps\/([^/]+)\/oauth-clients(?:\/([^/]+))?(?:\/(rotate))?$/,
    );
    if (oauthMatch) {
      const appId = decodeURIComponent(oauthMatch[1]!);
      const clientId = oauthMatch[2] ? decodeURIComponent(oauthMatch[2]) : null;
      const isRotate = oauthMatch[3] === "rotate";
      const app = tenant.apps.get(appId);
      if (!app) return error(404, "not_found", "app not found");
      const clients = tenant.clients.get(appId) ?? [];
      if (!clientId && method === "GET") {
        return json({ items: clients.map(clientInfo), next_cursor: null });
      }
      if (!clientId && method === "POST") {
        const body = await readJson(request);
        const type = String(body.client_type ?? "secret") as MockOAuthClient["client_type"];
        if (!["secret", "private_key_jwt", "workload", "aws_role"].includes(type)) {
          return error(400, "invalid_request", "invalid client type");
        }
        const client: MockOAuthClient = {
          id: randomUUID(),
          tenant_id: tenantId,
          app_id: appId,
          name: String(body.name ?? "client"),
          client_type: type,
          allowed_scopes: Array.isArray(body.allowed_scopes)
            ? body.allowed_scopes.map(String)
            : [],
          allowed_algorithms: Array.isArray(body.allowed_algorithms)
            ? body.allowed_algorithms.map(String)
            : [],
          jwks_url: typeof body.jwks_url === "string" ? body.jwks_url : null,
          workload_issuer:
            typeof body.workload_issuer === "string" ? body.workload_issuer : null,
          workload_audience:
            typeof body.workload_audience === "string"
              ? body.workload_audience
              : null,
          workload_subject_patterns: Array.isArray(body.workload_subject_patterns)
            ? body.workload_subject_patterns.map(String)
            : [],
          aws_role_arn:
            typeof body.aws_role_arn === "string" ? body.aws_role_arn : null,
          keys: [],
          registration_source: "management",
          registration_token_id: null,
          metadata_document_url: null,
          expires_at: null,
          last_used_at: null,
          created_at: now(),
          revoked_at: null,
        };
        let secret: string | undefined;
        if (type === "secret") {
          secret = randomSecret("sapcs_");
          state.credentialTenants.set(secret, tenantId);
        }
        clients.push(client);
        tenant.clients.set(appId, clients);
        return json({ client: clientInfo(client), ...(secret ? { secret } : {}) });
      }
      const client = clients.find((item) => item.id === clientId);
      if (!client) return error(404, "not_found", "client not found");
      if (clientId && !isRotate && method === "GET") return json(clientInfo(client));
      if (clientId && !isRotate && method === "DELETE") {
        client.revoked_at = now();
        return json({ revoked: true });
      }
      if (clientId && isRotate && method === "POST") {
        const body = await readJson(request);
        if (client.client_type === "secret") {
          const secret = randomSecret("sapcs_");
          state.credentialTenants.set(secret, tenantId);
          return json({ client: clientInfo(client), secret });
        }
        if (client.client_type === "private_key_jwt") {
          const jwk = body.jwk as
            | { kid?: string; alg?: string; jwk?: Record<string, unknown> }
            | undefined;
          if (!jwk?.kid || !jwk.alg || !jwk.jwk) {
            return error(400, "invalid_request", "replacement jwk required");
          }
          const key = {
            id: randomUUID(),
            kid: jwk.kid,
            alg: jwk.alg,
            jwk: jwk.jwk,
            expires_at: null,
            revoked_at: null,
            created_at: now(),
          };
          client.keys.push(key);
          return json({ client: clientInfo(client), key });
        }
        return error(400, "invalid_request", "client does not rotate");
      }
    }

    // Registration tokens.
    const regMatch = path.match(
      /^\/v1\/apps\/([^/]+)\/registration-tokens(?:\/([^/]+))?$/,
    );
    if (regMatch) {
      const appId = decodeURIComponent(regMatch[1]!);
      const tokenId = regMatch[2] ? decodeURIComponent(regMatch[2]) : null;
      const app = tenant.apps.get(appId);
      if (!app) return error(404, "not_found", "app not found");
      const tokens = tenant.regTokens.get(appId) ?? [];
      if (!tokenId && method === "GET") {
        return json({ items: tokens, next_cursor: null });
      }
      if (!tokenId && method === "POST") {
        const body = await readJson(request);
        const raw = randomSecret("saprt_");
        const token: MockRegToken = {
          id: randomUUID(),
          app_id: appId,
          name: String(body.name ?? "registration-token"),
          allowed_scopes: Array.isArray(body.allowed_scopes)
            ? body.allowed_scopes.map(String)
            : [],
          allowed_client_types: Array.isArray(body.allowed_client_types)
            ? (body.allowed_client_types.map(String) as MockRegToken["allowed_client_types"])
            : ["secret"],
          expires_at:
            typeof body.expires_at === "string"
              ? body.expires_at
              : "2027-01-01T00:00:00Z",
          max_uses: typeof body.max_uses === "number" ? body.max_uses : 1,
          uses_count: 0,
          created_at: now(),
          last_used_at: null,
          revoked_at: null,
          expired: false,
        };
        tokens.push(token);
        tenant.regTokens.set(appId, tokens);
        return json({ registration_token: raw, token });
      }
      const token = tokens.find((item) => item.id === tokenId);
      if (!token) return error(404, "not_found", "token not found");
      if (tokenId && method === "GET") return json(token);
      if (tokenId && method === "DELETE") {
        token.revoked_at = now();
        const revokeClients =
          url.searchParams.get("revoke_clients") === "true" ||
          (await readJson(request).catch(() => ({}))).revoke_clients === true;
        return json({ revoked: true, clients_revoked: revokeClients ? 1 : 0 });
      }
    }

    const metadataMatch = path.match(/^\/v1\/apps\/([^/]+)\/oauth-client-metadata$/);
    if (metadataMatch && method === "POST") {
      const appId = decodeURIComponent(metadataMatch[1]!);
      const app = tenant.apps.get(appId);
      if (!app) return error(404, "not_found", "app not found");
      const body = await readJson(request);
      const client: MockOAuthClient = {
        id: randomUUID(),
        tenant_id: tenantId,
        app_id: appId,
        name: typeof body.name === "string" && body.name ? body.name : "metadata-client",
        client_type: "private_key_jwt",
        allowed_scopes: Array.isArray(body.allowed_scopes)
          ? body.allowed_scopes.map(String)
          : [],
        allowed_algorithms: ["RS256"],
        jwks_url: null,
        workload_issuer: null,
        workload_audience: null,
        workload_subject_patterns: [],
        aws_role_arn: null,
        keys: [],
        registration_source: "metadata_document",
        registration_token_id: null,
        metadata_document_url: String(body.url ?? ""),
        expires_at: null,
        last_used_at: null,
        created_at: now(),
        revoked_at: null,
      };
      const clients = tenant.clients.get(appId) ?? [];
      clients.push(client);
      tenant.clients.set(appId, clients);
      return json(clientInfo(client));
    }

    const allowedMatch = path.match(/^\/v1\/apps\/([^/]+)\/(destinations|speaker-sources)$/);
    if (allowedMatch && method === "GET") {
      const appId = decodeURIComponent(allowedMatch[1]!);
      if (!tenant.apps.has(appId)) return error(404, "not_found", "app not found");
      return json({
        items: allowedMatch[2] === "destinations" ? ["local"] : ["external"],
        next_cursor: null,
      });
    }

    const appLimitMatch = path.match(/^\/v1\/apps\/([^/]+)\/limits$/);
    if (appLimitMatch && method === "PUT") {
      const appId = decodeURIComponent(appLimitMatch[1]!);
      const body = await readJson(request);
      return json({
        scope_kind: body.user_ref ? "user" : "app",
        scope_id: String(body.user_ref ?? appId),
        dimension: String(body.dimension ?? "concurrent_jobs"),
        limit_value: Number(body.limit_value ?? 0),
        previous_limit_value: null,
      });
    }

    if (path === "/v1/limits" && method === "GET") {
      const appId = url.searchParams.get("app_id");
      const userRef = url.searchParams.get("user_ref");
      const baseStatus = (scope_kind: string, scope_id: string, dimension: string, limit: number | null, used: number) => ({
        scope_kind,
        scope_id,
        dimension,
        limit_value: limit,
        used,
        reserved: 0,
        window_start: null,
      });
      const tenantLimits = [
        baseStatus("tenant", tenantId, "concurrent_jobs", 4, 1),
        baseStatus("tenant", tenantId, "stored_bytes", null, 1024),
      ];
      return json({
        tenant: tenantLimits,
        ...(appId
          ? {
              app: [
                baseStatus("app", appId, "concurrent_jobs", 2, 0),
                baseStatus("app", appId, "stored_bytes", null, 0),
              ],
              ...(userRef
                ? {
                    user: [baseStatus("user", `${appId}:${userRef}`, "concurrent_jobs", 1, 0)],
                  }
                : {}),
            }
          : {}),
      });
    }

    // Spend and budget alerts.
    if (path === "/v1/spend-limit") {
      if (method === "GET") return json(spendInfo(tenantId));
      if (method === "PUT") {
        const body = await readJson(request);
        const raw = body.limit_usd;
        if (raw === null || raw === undefined || raw === "") {
          tenant.tenantLimit = null;
        } else {
          const parsed = Number(raw);
          if (!Number.isFinite(parsed) || parsed < 0) {
            return error(400, "invalid_request", "invalid limit_usd");
          }
          tenant.tenantLimit = parsed.toFixed(2);
        }
        return json(spendInfo(tenantId));
      }
      if (method === "DELETE") {
        tenant.tenantLimit = null;
        return json(spendInfo(tenantId));
      }
    }
    if (path === "/v1/budget-alerts" && method === "GET") {
      return json(alertsInfo(tenantId));
    }
    if (path === "/v1/budget-alerts" && method === "PUT") {
      const body = await readJson(request);
      const amounts = Array.isArray(body.alert_amounts_usd)
        ? body.alert_amounts_usd.map(String)
        : [];
      const info = spendInfo(tenantId);
      const effective = info.effective_limit_usd === null ? null : Number(info.effective_limit_usd);
      const existing = new Set(tenant.alerts);
      for (const amount of amounts) {
        const parsed = Number(amount);
        if (!Number.isFinite(parsed) || parsed <= 0) {
          return error(400, "invalid_request", "invalid alert amount");
        }
        if (!existing.has(amount) && effective !== null && parsed > effective) {
          return error(400, "invalid_request", "new alerts cannot exceed the effective limit");
        }
      }
      tenant.alerts = amounts;
      return json(alertsInfo(tenantId));
    }
    if (path === "/v1/budget-alerts/history" && method === "GET") {
      return json({
        items: [
          {
            id: randomUUID(),
            batch_id: randomUUID(),
            tenant_id: tenantId,
            kind: "threshold",
            threshold_usd: "5",
            current_spend_usd: "12.50",
            limit_usd: "50.00",
            period_start: "2026-12-01T00:00:00Z",
            triggered_at: "2026-12-30T02:00:00Z",
          },
        ],
      });
    }

    // Contacts.
    if (path === "/v1/contacts" && method === "GET") {
      return json({
        items: tenant.contacts
          .filter((contact) => !contact.deleted)
          .map(contactInfo),
      });
    }
    if (path === "/v1/contacts" && method === "POST") {
      const body = await readJson(request);
      const address = String(body.address ?? "").toLowerCase();
      const purpose = String(body.purpose ?? "general");
      if (!address || !["billing", "security", "general"].includes(purpose)) {
        return error(400, "invalid_request", "invalid contact");
      }
      const contact: MockContact = {
        id: randomUUID(),
        purpose: purpose as MockContact["purpose"],
        address,
        verified: false,
        verified_at: null,
        created_at: now(),
        updated_at: now(),
      };
      tenant.contacts.push(contact);
      tenant.preferences.set(contact.id, {
        budget_alert: true,
        credential_created: true,
        credential_expiring: true,
      });
      const token = randomSecret("cv_");
      state.contactTokens.set(token, { tenantId, contactId: contact.id });
      state.messages.push({
        recipient: address,
        type: "contact",
        token,
        message_type: "verify_email",
      });
      return json(contactInfo(contact), 201);
    }
    const contactMatch = path.match(
      /^\/v1\/contacts\/([^/]+)(?:\/(verify|preferences))?$/,
    );
    if (contactMatch) {
      const contactId = decodeURIComponent(contactMatch[1]!);
      const action = contactMatch[2];
      const contact = tenant.contacts.find(
        (item) => item.id === contactId && !item.deleted,
      );
      if (!contact) return error(404, "not_found", "contact not found");
      if (!action && method === "DELETE") {
        contact.deleted = true;
        return json({ deleted: true });
      }
      if (action === "verify" && method === "POST") {
        contact.resendCount = (contact.resendCount ?? 0) + 1;
        if (contact.resendCount > 3) {
          return error(429, "rate_limited");
        }
        return json({ accepted: true, expires_in_seconds: 86400 }, 202);
      }
      if (action === "preferences" && method === "GET") {
        const prefs = tenant.preferences.get(contactId) ?? {
          budget_alert: true,
          credential_created: true,
          credential_expiring: true,
        };
        return json({ contact_id: contactId, address: contact.address, ...prefs });
      }
      if (action === "preferences" && method === "PUT") {
        const body = await readJson(request);
        const current = tenant.preferences.get(contactId) ?? {
          budget_alert: true,
          credential_created: true,
          credential_expiring: true,
        };
        const next: MockPreferences = {
          budget_alert:
            typeof body.budget_alert === "boolean"
              ? body.budget_alert
              : current.budget_alert,
          credential_created:
            typeof body.credential_created === "boolean"
              ? body.credential_created
              : current.credential_created,
          credential_expiring:
            typeof body.credential_expiring === "boolean"
              ? body.credential_expiring
              : current.credential_expiring,
        };
        tenant.preferences.set(contactId, next);
        return json({ contact_id: contactId, address: contact.address, ...next });
      }
    }

    // Reporting.
    if (path === "/v1/usage" && method === "GET") {
      return jsonReport(tenantId, "usage", url, url.searchParams.get("format"));
    }
    if (path === "/v1/costs" && method === "GET") {
      if (!state.dollarsEnabled) {
        return error(
          403,
          "dollar_amounts_disabled",
          "dollar amounts are disabled on this deployment; use /v1/usage",
        );
      }
      return jsonReport(tenantId, "costs", url, url.searchParams.get("format"));
    }

    // Audio upload, jobs and transcripts for quick start.
    if (path === "/v1/audio" && method === "POST") {
      const bytes = new Uint8Array(await request.arrayBuffer());
      return json({
        id: randomUUID(),
        recording_id: randomUUID(),
        size_bytes: bytes.byteLength,
      });
    }
    if (path === "/v1/jobs" && method === "POST") {
      const body = await readJson(request);
      const jobId = randomUUID();
      mockAppJobs.set(jobId, {
        audioId: String(body.audio_id ?? ""),
        result: transcriptResult(),
      });
      return json({ id: jobId, queue: "default", priority: 0 });
    }
    const jobMatch = path.match(/^\/v1\/jobs\/([^/]+)$/);
    if (jobMatch && method === "GET") {
      const jobId = decodeURIComponent(jobMatch[1]!);
      const job = mockAppJobs.get(jobId);
      if (!job) return error(404, "not_found", "job not found");
      return json({
        id: jobId,
        audio_id: job.audioId,
        status: "succeeded",
        result: job.result,
        error: null,
      });
    }
    const transcriptMatch = path.match(/^\/v1\/recordings\/([^/]+)\/transcript$/);
    if (transcriptMatch && method === "GET") {
      return json({
        recording_id: decodeURIComponent(transcriptMatch[1]!),
        status: "succeeded",
        parts: [
          {
            stream_id: 0,
            channel_index: 0,
            status: "succeeded",
            transcript: transcriptResult(),
          },
        ],
        provisional: null,
        drafts: [],
      });
    }

    return error(404, "not_found", `mock SAP has no route for ${method} ${path}`);
  },
});

function deletionImpact(app: MockApp) {
  const tenant = tenantFor(app.tenant_id);
  return {
    app_id: app.id,
    app_name: app.name,
    audio_objects: 0,
    session_chunks: 0,
    recordings: 0,
    transcripts: 0,
    sessions: 0,
    jobs: 0,
    speakers: 0,
    conversations: 0,
    tts_requests: 0,
    api_keys: tenant.keys.get(app.id)?.length ?? 0,
    oauth_clients: tenant.clients.get(app.id)?.length ?? 0,
    destinations: 1,
    speaker_sources: 1,
    resource_grants: 0,
    webhook_endpoints: 0,
    quota_policies: 0,
  };
}

console.log(`mock SAP listening on http://127.0.0.1:${server.port}`);
