/**
 * Generated low-level SAP admin operations from openapi/admin.json.
 * Run `bun run generate:client` to regenerate. Do not edit directly.
 *
 * Authentication, retries, and idempotency are caller-owned: pass headers/fetch
 * and any Idempotency-Key yourself. WebSocket operations are documented but
 * rejected by the HTTP client; use a WebSocket client for those routes.
 */
import type { operations as ApiOperations } from "./api-types";

export type HttpMethod = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";

export interface RawRequest {
  url: string;
  method?: HttpMethod;
  headers?: HeadersInit;
  body?: BodyInit | null;
  signal?: AbortSignal;
}

export async function sendRaw<T>(request: RawRequest, fetchImpl: typeof globalThis.fetch = fetch): Promise<T> {
  const response = await fetchImpl(request.url, {
    method: request.method ?? "GET",
    headers: request.headers,
    body: request.body,
    signal: request.signal,
  });
  if (!response.ok && response.status !== 304) {
    throw new Error(`SAP returned HTTP ${response.status}`);
  }
  if (response.status === 204 || response.status === 304) return undefined as T;
  return (await response.json()) as T;
}

export type AdminOperationId = keyof ApiOperations;

export type PathParamsFor<K extends AdminOperationId> = NonNullable<ApiOperations[K]["parameters"]["path"]>;
export type QueryParamsFor<K extends AdminOperationId> = NonNullable<ApiOperations[K]["parameters"]["query"]>;
type RequestBodyContainer<K extends AdminOperationId> =
  ApiOperations[K] extends { requestBody?: infer Body } ? Exclude<Body, undefined> : never;
type JsonRequestBody<K extends AdminOperationId> =
  [RequestBodyContainer<K>] extends [never]
    ? never
    : RequestBodyContainer<K> extends { content: { "application/json": infer Body } }
      ? Body
      : never;
type BinaryRequestBody<K extends AdminOperationId> =
  [RequestBodyContainer<K>] extends [never]
    ? never
    : RequestBodyContainer<K> extends { content: infer Content }
      ? "application/json" extends keyof Content
        ? never
        : BodyInit
      : never;
export type RequestBodyFor<K extends AdminOperationId> =
  [JsonRequestBody<K>] extends [never] ? BinaryRequestBody<K> : JsonRequestBody<K>;
type JsonResponseBody<K extends AdminOperationId> =
  ApiOperations[K] extends { responses: infer Responses }
    ? {
        [Status in keyof Responses]: Responses[Status] extends {
          content: { "application/json": infer Body };
        }
          ? Body
          : never;
      }[keyof Responses]
    : never;
export type OperationResponse<K extends AdminOperationId> =
  (typeof operations)[K]["websocket"] extends true
    ? never
    : (typeof operations)[K]["responseContentType"] extends "application/json"
      ? JsonResponseBody<K>
      : (typeof operations)[K]["responseContentType"] extends string
        ? Response
        : void;

type RequiresRequest<K extends AdminOperationId> = [PathParamsFor<K>] extends [never]
  ? [RequestBodyFor<K>] extends [never]
    ? false
    : true
  : true;

export type OperationRequest<K extends AdminOperationId> =
  ([PathParamsFor<K>] extends [never] ? { path?: never } : { path: PathParamsFor<K> }) &
    ([QueryParamsFor<K>] extends [never] ? { query?: never } : { query?: QueryParamsFor<K> }) &
    ([RequestBodyFor<K>] extends [never] ? { body?: never } : { body: RequestBodyFor<K> }) & {
      headers?: HeadersInit;
      signal?: AbortSignal;
    };

export type OperationArgs<K extends AdminOperationId> = RequiresRequest<K> extends true
  ? [request: OperationRequest<K>]
  : [request?: OperationRequest<K>];

export interface OperationMetadata {
  readonly operationId: AdminOperationId;
  readonly method: HttpMethod;
  readonly path: string;
  readonly summary: string;
  readonly tag: string;
  readonly pathParams: readonly string[];
  readonly queryParams: readonly string[];
  readonly headerParams: readonly string[];
  readonly hasRequestBody: boolean;
  readonly requestContentType: string | null;
  readonly responseContentType: string | null;
  readonly successStatus: number;
  readonly websocket: boolean;
}

export const operations = {
  activateTenant: {
    operationId: "activateTenant",
    method: "POST",
    path: "/v1/admin/tenants/{tenant_id}/activate",
    summary: "Activate a tenant",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  allowDestination: {
    operationId: "allowDestination",
    method: "POST",
    path: "/v1/admin/apps/{app_id}/destinations",
    summary: "Allow an audio destination",
    tag: "admin",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  allowSpeakerSource: {
    operationId: "allowSpeakerSource",
    method: "POST",
    path: "/v1/admin/apps/{app_id}/speaker-sources",
    summary: "Allow a named speaker source",
    tag: "admin",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  approveTenantSignup: {
    operationId: "approveTenantSignup",
    method: "POST",
    path: "/v1/admin/tenants/{tenant_id}/approve",
    summary: "Approve a pending tenant sign-up",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  bindOidcIdentity: {
    operationId: "bindOidcIdentity",
    method: "POST",
    path: "/v1/admin/oidc-identities",
    summary: "Bind an OIDC identity",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  clearAdminEmailSuppression: {
    operationId: "clearAdminEmailSuppression",
    method: "DELETE",
    path: "/v1/admin/email/suppressions/{address_hash}",
    summary: "Clear an email bounce or complaint suppression",
    tag: "admin",
    pathParams: ["address_hash"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createAdminCredential: {
    operationId: "createAdminCredential",
    method: "POST",
    path: "/v1/admin/credentials",
    summary: "Create a scoped admin credential",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createApp: {
    operationId: "createApp",
    method: "POST",
    path: "/v1/admin/apps",
    summary: "Create an app",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createAppKey: {
    operationId: "createAppKey",
    method: "POST",
    path: "/v1/admin/apps/{app_id}/keys",
    summary: "Create an app API key",
    tag: "admin",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createOAuthClient: {
    operationId: "createOAuthClient",
    method: "POST",
    path: "/v1/admin/oauth-clients",
    summary: "Register an OAuth client",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createTenant: {
    operationId: "createTenant",
    method: "POST",
    path: "/v1/admin/tenants",
    summary: "Create a tenant",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createTenantInvite: {
    operationId: "createTenantInvite",
    method: "POST",
    path: "/v1/admin/tenant-invites",
    summary: "Create a single-use tenant invitation",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createTenantKey: {
    operationId: "createTenantKey",
    method: "POST",
    path: "/v1/admin/tenants/{tenant_id}/keys",
    summary: "Create a tenant-level API key",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createWorkerKey: {
    operationId: "createWorkerKey",
    method: "POST",
    path: "/v1/admin/worker-keys",
    summary: "Create a worker credential",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  deleteApp: {
    operationId: "deleteApp",
    method: "DELETE",
    path: "/v1/admin/apps/{app_id}",
    summary: "Delete an empty app",
    tag: "admin",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  deleteDestination: {
    operationId: "deleteDestination",
    method: "DELETE",
    path: "/v1/admin/apps/{app_id}/destinations/{name}",
    summary: "Remove an allowed audio destination",
    tag: "admin",
    pathParams: ["app_id", "name"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  deleteOidcIdentity: {
    operationId: "deleteOidcIdentity",
    method: "DELETE",
    path: "/v1/admin/oidc-identities/{identity_id}",
    summary: "Delete an OIDC identity mapping",
    tag: "admin",
    pathParams: ["identity_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  deleteQuota: {
    operationId: "deleteQuota",
    method: "DELETE",
    path: "/v1/admin/quotas/{policy_id}",
    summary: "Delete a quota policy",
    tag: "admin",
    pathParams: ["policy_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  deleteSpeakerSource: {
    operationId: "deleteSpeakerSource",
    method: "DELETE",
    path: "/v1/admin/apps/{app_id}/speaker-sources/{name}",
    summary: "Remove an allowed speaker source",
    tag: "admin",
    pathParams: ["app_id", "name"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  deleteTenant: {
    operationId: "deleteTenant",
    method: "DELETE",
    path: "/v1/admin/tenants/{tenant_id}",
    summary: "Delete a tenant and its content",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  deleteTenantSettings: {
    operationId: "deleteTenantSettings",
    method: "DELETE",
    path: "/v1/admin/tenants/{tenant_id}/settings",
    summary: "Delete per-tenant settings overrides",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  exportSettings: {
    operationId: "exportSettings",
    method: "GET",
    path: "/v1/admin/settings/export",
    summary: "Export current runtime settings as TOML",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getAdminBudgetAlerts: {
    operationId: "getAdminBudgetAlerts",
    method: "GET",
    path: "/v1/admin/tenants/{tenant_id}/budget-alerts",
    summary: "Get a tenant's budget alert settings, active state, and current spend",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getAdminClusterState: {
    operationId: "getAdminClusterState",
    method: "GET",
    path: "/v1/admin/cluster",
    summary: "Read cluster nodes, hardware, placement and model metrics",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getAdminCredential: {
    operationId: "getAdminCredential",
    method: "GET",
    path: "/v1/admin/credentials/{key_id}",
    summary: "Get a scoped admin credential",
    tag: "admin",
    pathParams: ["key_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getAdminEmailStats: {
    operationId: "getAdminEmailStats",
    method: "GET",
    path: "/v1/admin/email/stats",
    summary: "Get admin email delivery statistics",
    tag: "admin",
    pathParams: [],
    queryParams: ["tenant_id", "message_type", "after", "before"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getAdminJob: {
    operationId: "getAdminJob",
    method: "GET",
    path: "/v1/admin/jobs/{job_id}",
    summary: "Read one job with models used but no tenant content",
    tag: "admin",
    pathParams: ["job_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getAdminModel: {
    operationId: "getAdminModel",
    method: "GET",
    path: "/v1/admin/models/{model_id}",
    summary: "Read one configured or stored model",
    tag: "admin",
    pathParams: ["model_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getAdminPerformance: {
    operationId: "getAdminPerformance",
    method: "GET",
    path: "/v1/admin/performance",
    summary: "Report throughput, latency percentiles, queue delay, errors and capacity",
    tag: "admin",
    pathParams: [],
    queryParams: ["from", "to", "step"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getAdminSpendDefaults: {
    operationId: "getAdminSpendDefaults",
    method: "GET",
    path: "/v1/admin/spend-defaults",
    summary: "Get deployment spend defaults for new tenants",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getAdminSpendLimit: {
    operationId: "getAdminSpendLimit",
    method: "GET",
    path: "/v1/admin/tenants/{tenant_id}/spend-limit",
    summary: "Get a tenant's spend limit, reset period, and current spend",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getApp: {
    operationId: "getApp",
    method: "GET",
    path: "/v1/admin/apps/{app_id}",
    summary: "Get an app",
    tag: "admin",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getDestination: {
    operationId: "getDestination",
    method: "GET",
    path: "/v1/admin/apps/{app_id}/destinations/{name}",
    summary: "Get an allowed audio destination",
    tag: "admin",
    pathParams: ["app_id", "name"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getKey: {
    operationId: "getKey",
    method: "GET",
    path: "/v1/admin/keys/{key_id}",
    summary: "Get API key metadata",
    tag: "admin",
    pathParams: ["key_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getOAuthClient: {
    operationId: "getOAuthClient",
    method: "GET",
    path: "/v1/admin/oauth-clients/{client_id}",
    summary: "Get an OAuth client",
    tag: "admin",
    pathParams: ["client_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getOidcIdentity: {
    operationId: "getOidcIdentity",
    method: "GET",
    path: "/v1/admin/oidc-identities/{identity_id}",
    summary: "Get an OIDC identity mapping",
    tag: "admin",
    pathParams: ["identity_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getQuota: {
    operationId: "getQuota",
    method: "GET",
    path: "/v1/admin/quotas/{policy_id}",
    summary: "Get a quota policy",
    tag: "admin",
    pathParams: ["policy_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getSettings: {
    operationId: "getSettings",
    method: "GET",
    path: "/v1/admin/settings",
    summary: "Get current effective runtime settings",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getSettingsStatus: {
    operationId: "getSettingsStatus",
    method: "GET",
    path: "/v1/admin/settings/status",
    summary: "Report applied settings versions and node alerts",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getSettingsVersion: {
    operationId: "getSettingsVersion",
    method: "GET",
    path: "/v1/admin/settings/history/{version}",
    summary: "Get one runtime settings version",
    tag: "admin",
    pathParams: ["version"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getSpeakerSource: {
    operationId: "getSpeakerSource",
    method: "GET",
    path: "/v1/admin/apps/{app_id}/speaker-sources/{name}",
    summary: "Get an allowed speaker source",
    tag: "admin",
    pathParams: ["app_id", "name"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getTenant: {
    operationId: "getTenant",
    method: "GET",
    path: "/v1/admin/tenants/{tenant_id}",
    summary: "Get a tenant",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getTenantSettings: {
    operationId: "getTenantSettings",
    method: "GET",
    path: "/v1/admin/tenants/{tenant_id}/settings",
    summary: "Get per-tenant settings overrides",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getWorkerKey: {
    operationId: "getWorkerKey",
    method: "GET",
    path: "/v1/admin/worker-keys/{key_id}",
    summary: "Get a worker credential",
    tag: "admin",
    pathParams: ["key_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminAudit: {
    operationId: "listAdminAudit",
    method: "GET",
    path: "/v1/admin/audit",
    summary: "List admin audit records across tenants",
    tag: "admin",
    pathParams: [],
    queryParams: ["tenant_id", "action", "target_type", "target_id", "actor_principal_id", "actor_key_id", "reported_actor", "after", "before", "cursor", "limit"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminBudgetAlertHistory: {
    operationId: "listAdminBudgetAlertHistory",
    method: "GET",
    path: "/v1/admin/tenants/{tenant_id}/budget-alerts/history",
    summary: "List a tenant's budget alert history",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminCosts: {
    operationId: "listAdminCosts",
    method: "GET",
    path: "/v1/admin/costs",
    summary: "Aggregate costs across tenants with raw, markup and tenant price split",
    tag: "admin",
    pathParams: [],
    queryParams: ["from", "to", "tenant_id", "app_id", "user_id", "recording_id", "model", "machine", "resource_type", "group_by", "step", "cursor", "limit", "format"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminCredentials: {
    operationId: "listAdminCredentials",
    method: "GET",
    path: "/v1/admin/credentials",
    summary: "List scoped admin credentials",
    tag: "admin",
    pathParams: [],
    queryParams: ["limit", "cursor"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminEmailSuppressions: {
    operationId: "listAdminEmailSuppressions",
    method: "GET",
    path: "/v1/admin/email/suppressions",
    summary: "List email bounce and complaint suppressions",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminJobs: {
    operationId: "listAdminJobs",
    method: "GET",
    path: "/v1/admin/jobs",
    summary: "List jobs without transcript content or raw errors",
    tag: "admin",
    pathParams: [],
    queryParams: ["tenant_id", "app_id", "session_id", "status", "queue", "model_id", "cursor", "limit"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminMachineCosts: {
    operationId: "listAdminMachineCosts",
    method: "GET",
    path: "/v1/admin/costs/machines",
    summary: "Report cost, use and idle time per machine",
    tag: "admin",
    pathParams: [],
    queryParams: ["from", "to", "machine", "cursor", "limit", "format"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminModelAudit: {
    operationId: "listAdminModelAudit",
    method: "GET",
    path: "/v1/admin/model-audit",
    summary: "List model audit records across tenants",
    tag: "admin",
    pathParams: [],
    queryParams: ["tenant_id", "app_id", "session_id", "job_id", "model", "checksum", "override", "purpose", "after", "before", "cursor", "limit"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminModelEvaluations: {
    operationId: "listAdminModelEvaluations",
    method: "GET",
    path: "/v1/admin/model-evaluations",
    summary: "List model evaluation gate results",
    tag: "admin",
    pathParams: [],
    queryParams: ["model_id", "model_version", "after", "before", "cursor", "limit"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminModels: {
    operationId: "listAdminModels",
    method: "GET",
    path: "/v1/admin/models",
    summary: "List configured and stored models",
    tag: "admin",
    pathParams: [],
    queryParams: ["cursor", "limit"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminModelShadows: {
    operationId: "listAdminModelShadows",
    method: "GET",
    path: "/v1/admin/model-shadows",
    summary: "List model shadow evaluation results",
    tag: "admin",
    pathParams: [],
    queryParams: ["model_id", "model_version", "session_id", "job_id", "outcome", "after", "before", "cursor", "limit"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminModelVersions: {
    operationId: "listAdminModelVersions",
    method: "GET",
    path: "/v1/admin/models/{model_id}/versions",
    summary: "List stored versions for one model",
    tag: "admin",
    pathParams: ["model_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminOverheadCosts: {
    operationId: "listAdminOverheadCosts",
    method: "GET",
    path: "/v1/admin/costs/overhead",
    summary: "Report deployment overhead and idle cost by cause and tenant",
    tag: "admin",
    pathParams: [],
    queryParams: ["from", "to", "tenant_id", "cursor", "limit", "format"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminUsage: {
    operationId: "listAdminUsage",
    method: "GET",
    path: "/v1/admin/usage",
    summary: "Aggregate usage across tenants with filters, steps, cursors and CSV",
    tag: "admin",
    pathParams: [],
    queryParams: ["from", "to", "tenant_id", "app_id", "user_id", "recording_id", "model", "machine", "resource_type", "group_by", "step", "cursor", "limit", "format"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminWorkers: {
    operationId: "listAdminWorkers",
    method: "GET",
    path: "/v1/admin/workers",
    summary: "List worker identities holding active leases",
    tag: "admin",
    pathParams: [],
    queryParams: ["tenant_id", "app_id"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAdminWorkQueues: {
    operationId: "listAdminWorkQueues",
    method: "GET",
    path: "/v1/admin/queues",
    summary: "Summarize work queues by status",
    tag: "admin",
    pathParams: [],
    queryParams: ["tenant_id", "app_id"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAppKeys: {
    operationId: "listAppKeys",
    method: "GET",
    path: "/v1/admin/apps/{app_id}/keys",
    summary: "List app API keys",
    tag: "admin",
    pathParams: ["app_id"],
    queryParams: ["limit", "cursor"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listApps: {
    operationId: "listApps",
    method: "GET",
    path: "/v1/admin/apps",
    summary: "List apps",
    tag: "admin",
    pathParams: [],
    queryParams: ["tenant_id", "limit", "cursor"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listDestinations: {
    operationId: "listDestinations",
    method: "GET",
    path: "/v1/admin/apps/{app_id}/destinations",
    summary: "List allowed audio destinations",
    tag: "admin",
    pathParams: ["app_id"],
    queryParams: ["limit", "cursor"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listKeys: {
    operationId: "listKeys",
    method: "GET",
    path: "/v1/admin/keys",
    summary: "List API keys",
    tag: "admin",
    pathParams: [],
    queryParams: ["tenant_id", "app_id", "role", "limit", "cursor"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listOAuthClients: {
    operationId: "listOAuthClients",
    method: "GET",
    path: "/v1/admin/oauth-clients",
    summary: "List OAuth clients",
    tag: "admin",
    pathParams: [],
    queryParams: ["tenant_id", "app_id"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listOidcIdentities: {
    operationId: "listOidcIdentities",
    method: "GET",
    path: "/v1/admin/oidc-identities",
    summary: "List OIDC identity mappings",
    tag: "admin",
    pathParams: [],
    queryParams: ["app_id", "principal_id", "issuer", "include_disabled", "limit", "cursor"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listQuotas: {
    operationId: "listQuotas",
    method: "GET",
    path: "/v1/admin/quotas",
    summary: "List quota policies",
    tag: "admin",
    pathParams: [],
    queryParams: ["tenant_id", "app_id", "scope_kind", "dimension", "limit", "cursor"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listSettingsHistory: {
    operationId: "listSettingsHistory",
    method: "GET",
    path: "/v1/admin/settings/history",
    summary: "List immutable runtime settings versions",
    tag: "admin",
    pathParams: [],
    queryParams: ["limit", "before"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listSpeakerSources: {
    operationId: "listSpeakerSources",
    method: "GET",
    path: "/v1/admin/apps/{app_id}/speaker-sources",
    summary: "List allowed speaker sources",
    tag: "admin",
    pathParams: ["app_id"],
    queryParams: ["limit", "cursor"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listTenantInvites: {
    operationId: "listTenantInvites",
    method: "GET",
    path: "/v1/admin/tenant-invites",
    summary: "List tenant invitations",
    tag: "admin",
    pathParams: [],
    queryParams: ["limit", "cursor"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listTenantKeys: {
    operationId: "listTenantKeys",
    method: "GET",
    path: "/v1/admin/tenants/{tenant_id}/keys",
    summary: "List tenant-level API keys",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: ["limit", "cursor"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listTenants: {
    operationId: "listTenants",
    method: "GET",
    path: "/v1/admin/tenants",
    summary: "List tenants",
    tag: "admin",
    pathParams: [],
    queryParams: ["state", "limit", "cursor"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listWorkerKeys: {
    operationId: "listWorkerKeys",
    method: "GET",
    path: "/v1/admin/worker-keys",
    summary: "List worker credentials",
    tag: "admin",
    pathParams: [],
    queryParams: ["limit", "cursor"],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  openapiAdmin: {
    operationId: "openapiAdmin",
    method: "GET",
    path: "/openapi/admin.json",
    summary: "Fetch the admin OpenAPI document",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  previewSettings: {
    operationId: "previewSettings",
    method: "POST",
    path: "/v1/admin/settings/preview",
    summary: "Preview and validate a runtime settings change",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  promoteAdminModel: {
    operationId: "promoteAdminModel",
    method: "POST",
    path: "/v1/admin/models/{model_id}/promote",
    summary: "Promote a validated model manifest after its evaluation gate passes",
    tag: "admin",
    pathParams: ["model_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  putDestination: {
    operationId: "putDestination",
    method: "PUT",
    path: "/v1/admin/apps/{app_id}/destinations/{name}",
    summary: "Allow an audio destination idempotently",
    tag: "admin",
    pathParams: ["app_id", "name"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  putSpeakerSource: {
    operationId: "putSpeakerSource",
    method: "PUT",
    path: "/v1/admin/apps/{app_id}/speaker-sources/{name}",
    summary: "Allow a speaker source idempotently",
    tag: "admin",
    pathParams: ["app_id", "name"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  putTenantSettings: {
    operationId: "putTenantSettings",
    method: "PUT",
    path: "/v1/admin/tenants/{tenant_id}/settings",
    summary: "Replace per-tenant settings overrides",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  recordAdminModelEvaluation: {
    operationId: "recordAdminModelEvaluation",
    method: "POST",
    path: "/v1/admin/model-evaluations",
    summary: "Record a model evaluation gate result",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  rejectTenantSignup: {
    operationId: "rejectTenantSignup",
    method: "POST",
    path: "/v1/admin/tenants/{tenant_id}/reject",
    summary: "Reject a pending tenant sign-up",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  restoreSettings: {
    operationId: "restoreSettings",
    method: "POST",
    path: "/v1/admin/settings/restore/{version}",
    summary: "Restore a previous runtime settings version as a new version",
    tag: "admin",
    pathParams: ["version"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  revokeAdminCredential: {
    operationId: "revokeAdminCredential",
    method: "DELETE",
    path: "/v1/admin/credentials/{key_id}",
    summary: "Revoke a scoped admin credential",
    tag: "admin",
    pathParams: ["key_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  revokeKey: {
    operationId: "revokeKey",
    method: "DELETE",
    path: "/v1/admin/keys/{key_id}",
    summary: "Revoke an API key",
    tag: "admin",
    pathParams: ["key_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  revokeOAuthClient: {
    operationId: "revokeOAuthClient",
    method: "DELETE",
    path: "/v1/admin/oauth-clients/{client_id}",
    summary: "Revoke an OAuth client",
    tag: "admin",
    pathParams: ["client_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  revokeTenantInvite: {
    operationId: "revokeTenantInvite",
    method: "DELETE",
    path: "/v1/admin/tenant-invites/{invite_id}",
    summary: "Revoke a tenant invitation",
    tag: "admin",
    pathParams: ["invite_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  revokeWorkerKey: {
    operationId: "revokeWorkerKey",
    method: "DELETE",
    path: "/v1/admin/worker-keys/{key_id}",
    summary: "Revoke a worker credential",
    tag: "admin",
    pathParams: ["key_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  rollbackAdminModel: {
    operationId: "rollbackAdminModel",
    method: "POST",
    path: "/v1/admin/models/{model_id}/rollback",
    summary: "Roll a model back to its most recently retired version",
    tag: "admin",
    pathParams: ["model_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  rotateAdminCredential: {
    operationId: "rotateAdminCredential",
    method: "POST",
    path: "/v1/admin/credentials/{key_id}/rotate",
    summary: "Rotate a scoped admin credential with an overlap",
    tag: "admin",
    pathParams: ["key_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  rotateKey: {
    operationId: "rotateKey",
    method: "POST",
    path: "/v1/admin/keys/{key_id}/rotate",
    summary: "Rotate an API key with an overlap",
    tag: "admin",
    pathParams: ["key_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  rotateOAuthClient: {
    operationId: "rotateOAuthClient",
    method: "POST",
    path: "/v1/admin/oauth-clients/{client_id}/rotate",
    summary: "Rotate an OAuth client secret or signing key",
    tag: "admin",
    pathParams: ["client_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  rotateWorkerKey: {
    operationId: "rotateWorkerKey",
    method: "POST",
    path: "/v1/admin/worker-keys/{key_id}/rotate",
    summary: "Rotate a worker credential with an overlap",
    tag: "admin",
    pathParams: ["key_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  saveSettings: {
    operationId: "saveSettings",
    method: "POST",
    path: "/v1/admin/settings",
    summary: "Validate, save, and apply a new runtime settings version",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  setAdminBudgetAlerts: {
    operationId: "setAdminBudgetAlerts",
    method: "PUT",
    path: "/v1/admin/tenants/{tenant_id}/budget-alerts",
    summary: "Set a tenant's budget alert amounts",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  setAdminSpendLimit: {
    operationId: "setAdminSpendLimit",
    method: "PUT",
    path: "/v1/admin/tenants/{tenant_id}/spend-limit",
    summary: "Set or remove a tenant's admin spend maximum",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  setAdminSpendPeriod: {
    operationId: "setAdminSpendPeriod",
    method: "PUT",
    path: "/v1/admin/tenants/{tenant_id}/spend-period",
    summary: "Change a tenant's spend reset period",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  setQuota: {
    operationId: "setQuota",
    method: "POST",
    path: "/v1/admin/quotas",
    summary: "Set a quota policy",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  suspendTenant: {
    operationId: "suspendTenant",
    method: "POST",
    path: "/v1/admin/tenants/{tenant_id}/suspend",
    summary: "Suspend a tenant",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  updateAdminCredential: {
    operationId: "updateAdminCredential",
    method: "PATCH",
    path: "/v1/admin/credentials/{key_id}",
    summary: "Update a scoped admin credential",
    tag: "admin",
    pathParams: ["key_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  updateAdminSpendDefaults: {
    operationId: "updateAdminSpendDefaults",
    method: "PUT",
    path: "/v1/admin/spend-defaults",
    summary: "Update deployment spend defaults for new tenants",
    tag: "admin",
    pathParams: [],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  updateApp: {
    operationId: "updateApp",
    method: "PATCH",
    path: "/v1/admin/apps/{app_id}",
    summary: "Rename an app",
    tag: "admin",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  updateKey: {
    operationId: "updateKey",
    method: "PATCH",
    path: "/v1/admin/keys/{key_id}",
    summary: "Update API key scopes or expiry",
    tag: "admin",
    pathParams: ["key_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  updateOidcIdentity: {
    operationId: "updateOidcIdentity",
    method: "PATCH",
    path: "/v1/admin/oidc-identities/{identity_id}",
    summary: "Update an OIDC identity mapping",
    tag: "admin",
    pathParams: ["identity_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  updateQuota: {
    operationId: "updateQuota",
    method: "PATCH",
    path: "/v1/admin/quotas/{policy_id}",
    summary: "Update a quota policy limit",
    tag: "admin",
    pathParams: ["policy_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  updateTenant: {
    operationId: "updateTenant",
    method: "PATCH",
    path: "/v1/admin/tenants/{tenant_id}",
    summary: "Update a tenant name or lifecycle state",
    tag: "admin",
    pathParams: ["tenant_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  updateWorkerKey: {
    operationId: "updateWorkerKey",
    method: "PATCH",
    path: "/v1/admin/worker-keys/{key_id}",
    summary: "Update a worker credential expiry",
    tag: "admin",
    pathParams: ["key_id"],
    queryParams: [],
    headerParams: [],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
} as const satisfies Record<AdminOperationId, OperationMetadata>;

export type GeneratedFetch = (input: string, init?: RequestInit) => Promise<Response>;

export interface GeneratedClientOptions {
  baseUrl: string;
  /** Caller-owned fetch implementation; defaults to globalThis.fetch. */
  fetch?: GeneratedFetch;
  /** Caller-owned headers sent on every request. */
  headers?: HeadersInit;
}

export interface GeneratedClient {
  activateTenant(...args: OperationArgs<"activateTenant">): Promise<OperationResponse<"activateTenant">>;
  allowDestination(...args: OperationArgs<"allowDestination">): Promise<OperationResponse<"allowDestination">>;
  allowSpeakerSource(...args: OperationArgs<"allowSpeakerSource">): Promise<OperationResponse<"allowSpeakerSource">>;
  approveTenantSignup(...args: OperationArgs<"approveTenantSignup">): Promise<OperationResponse<"approveTenantSignup">>;
  bindOidcIdentity(...args: OperationArgs<"bindOidcIdentity">): Promise<OperationResponse<"bindOidcIdentity">>;
  clearAdminEmailSuppression(...args: OperationArgs<"clearAdminEmailSuppression">): Promise<OperationResponse<"clearAdminEmailSuppression">>;
  createAdminCredential(...args: OperationArgs<"createAdminCredential">): Promise<OperationResponse<"createAdminCredential">>;
  createApp(...args: OperationArgs<"createApp">): Promise<OperationResponse<"createApp">>;
  createAppKey(...args: OperationArgs<"createAppKey">): Promise<OperationResponse<"createAppKey">>;
  createOAuthClient(...args: OperationArgs<"createOAuthClient">): Promise<OperationResponse<"createOAuthClient">>;
  createTenant(...args: OperationArgs<"createTenant">): Promise<OperationResponse<"createTenant">>;
  createTenantInvite(...args: OperationArgs<"createTenantInvite">): Promise<OperationResponse<"createTenantInvite">>;
  createTenantKey(...args: OperationArgs<"createTenantKey">): Promise<OperationResponse<"createTenantKey">>;
  createWorkerKey(...args: OperationArgs<"createWorkerKey">): Promise<OperationResponse<"createWorkerKey">>;
  deleteApp(...args: OperationArgs<"deleteApp">): Promise<OperationResponse<"deleteApp">>;
  deleteDestination(...args: OperationArgs<"deleteDestination">): Promise<OperationResponse<"deleteDestination">>;
  deleteOidcIdentity(...args: OperationArgs<"deleteOidcIdentity">): Promise<OperationResponse<"deleteOidcIdentity">>;
  deleteQuota(...args: OperationArgs<"deleteQuota">): Promise<OperationResponse<"deleteQuota">>;
  deleteSpeakerSource(...args: OperationArgs<"deleteSpeakerSource">): Promise<OperationResponse<"deleteSpeakerSource">>;
  deleteTenant(...args: OperationArgs<"deleteTenant">): Promise<OperationResponse<"deleteTenant">>;
  deleteTenantSettings(...args: OperationArgs<"deleteTenantSettings">): Promise<OperationResponse<"deleteTenantSettings">>;
  exportSettings(...args: OperationArgs<"exportSettings">): Promise<OperationResponse<"exportSettings">>;
  getAdminBudgetAlerts(...args: OperationArgs<"getAdminBudgetAlerts">): Promise<OperationResponse<"getAdminBudgetAlerts">>;
  getAdminClusterState(...args: OperationArgs<"getAdminClusterState">): Promise<OperationResponse<"getAdminClusterState">>;
  getAdminCredential(...args: OperationArgs<"getAdminCredential">): Promise<OperationResponse<"getAdminCredential">>;
  getAdminEmailStats(...args: OperationArgs<"getAdminEmailStats">): Promise<OperationResponse<"getAdminEmailStats">>;
  getAdminJob(...args: OperationArgs<"getAdminJob">): Promise<OperationResponse<"getAdminJob">>;
  getAdminModel(...args: OperationArgs<"getAdminModel">): Promise<OperationResponse<"getAdminModel">>;
  getAdminPerformance(...args: OperationArgs<"getAdminPerformance">): Promise<OperationResponse<"getAdminPerformance">>;
  getAdminSpendDefaults(...args: OperationArgs<"getAdminSpendDefaults">): Promise<OperationResponse<"getAdminSpendDefaults">>;
  getAdminSpendLimit(...args: OperationArgs<"getAdminSpendLimit">): Promise<OperationResponse<"getAdminSpendLimit">>;
  getApp(...args: OperationArgs<"getApp">): Promise<OperationResponse<"getApp">>;
  getDestination(...args: OperationArgs<"getDestination">): Promise<OperationResponse<"getDestination">>;
  getKey(...args: OperationArgs<"getKey">): Promise<OperationResponse<"getKey">>;
  getOAuthClient(...args: OperationArgs<"getOAuthClient">): Promise<OperationResponse<"getOAuthClient">>;
  getOidcIdentity(...args: OperationArgs<"getOidcIdentity">): Promise<OperationResponse<"getOidcIdentity">>;
  getQuota(...args: OperationArgs<"getQuota">): Promise<OperationResponse<"getQuota">>;
  getSettings(...args: OperationArgs<"getSettings">): Promise<OperationResponse<"getSettings">>;
  getSettingsStatus(...args: OperationArgs<"getSettingsStatus">): Promise<OperationResponse<"getSettingsStatus">>;
  getSettingsVersion(...args: OperationArgs<"getSettingsVersion">): Promise<OperationResponse<"getSettingsVersion">>;
  getSpeakerSource(...args: OperationArgs<"getSpeakerSource">): Promise<OperationResponse<"getSpeakerSource">>;
  getTenant(...args: OperationArgs<"getTenant">): Promise<OperationResponse<"getTenant">>;
  getTenantSettings(...args: OperationArgs<"getTenantSettings">): Promise<OperationResponse<"getTenantSettings">>;
  getWorkerKey(...args: OperationArgs<"getWorkerKey">): Promise<OperationResponse<"getWorkerKey">>;
  listAdminAudit(...args: OperationArgs<"listAdminAudit">): Promise<OperationResponse<"listAdminAudit">>;
  listAdminBudgetAlertHistory(...args: OperationArgs<"listAdminBudgetAlertHistory">): Promise<OperationResponse<"listAdminBudgetAlertHistory">>;
  listAdminCosts(...args: OperationArgs<"listAdminCosts">): Promise<OperationResponse<"listAdminCosts">>;
  listAdminCredentials(...args: OperationArgs<"listAdminCredentials">): Promise<OperationResponse<"listAdminCredentials">>;
  listAdminEmailSuppressions(...args: OperationArgs<"listAdminEmailSuppressions">): Promise<OperationResponse<"listAdminEmailSuppressions">>;
  listAdminJobs(...args: OperationArgs<"listAdminJobs">): Promise<OperationResponse<"listAdminJobs">>;
  listAdminMachineCosts(...args: OperationArgs<"listAdminMachineCosts">): Promise<OperationResponse<"listAdminMachineCosts">>;
  listAdminModelAudit(...args: OperationArgs<"listAdminModelAudit">): Promise<OperationResponse<"listAdminModelAudit">>;
  listAdminModelEvaluations(...args: OperationArgs<"listAdminModelEvaluations">): Promise<OperationResponse<"listAdminModelEvaluations">>;
  listAdminModels(...args: OperationArgs<"listAdminModels">): Promise<OperationResponse<"listAdminModels">>;
  listAdminModelShadows(...args: OperationArgs<"listAdminModelShadows">): Promise<OperationResponse<"listAdminModelShadows">>;
  listAdminModelVersions(...args: OperationArgs<"listAdminModelVersions">): Promise<OperationResponse<"listAdminModelVersions">>;
  listAdminOverheadCosts(...args: OperationArgs<"listAdminOverheadCosts">): Promise<OperationResponse<"listAdminOverheadCosts">>;
  listAdminUsage(...args: OperationArgs<"listAdminUsage">): Promise<OperationResponse<"listAdminUsage">>;
  listAdminWorkers(...args: OperationArgs<"listAdminWorkers">): Promise<OperationResponse<"listAdminWorkers">>;
  listAdminWorkQueues(...args: OperationArgs<"listAdminWorkQueues">): Promise<OperationResponse<"listAdminWorkQueues">>;
  listAppKeys(...args: OperationArgs<"listAppKeys">): Promise<OperationResponse<"listAppKeys">>;
  listApps(...args: OperationArgs<"listApps">): Promise<OperationResponse<"listApps">>;
  listDestinations(...args: OperationArgs<"listDestinations">): Promise<OperationResponse<"listDestinations">>;
  listKeys(...args: OperationArgs<"listKeys">): Promise<OperationResponse<"listKeys">>;
  listOAuthClients(...args: OperationArgs<"listOAuthClients">): Promise<OperationResponse<"listOAuthClients">>;
  listOidcIdentities(...args: OperationArgs<"listOidcIdentities">): Promise<OperationResponse<"listOidcIdentities">>;
  listQuotas(...args: OperationArgs<"listQuotas">): Promise<OperationResponse<"listQuotas">>;
  listSettingsHistory(...args: OperationArgs<"listSettingsHistory">): Promise<OperationResponse<"listSettingsHistory">>;
  listSpeakerSources(...args: OperationArgs<"listSpeakerSources">): Promise<OperationResponse<"listSpeakerSources">>;
  listTenantInvites(...args: OperationArgs<"listTenantInvites">): Promise<OperationResponse<"listTenantInvites">>;
  listTenantKeys(...args: OperationArgs<"listTenantKeys">): Promise<OperationResponse<"listTenantKeys">>;
  listTenants(...args: OperationArgs<"listTenants">): Promise<OperationResponse<"listTenants">>;
  listWorkerKeys(...args: OperationArgs<"listWorkerKeys">): Promise<OperationResponse<"listWorkerKeys">>;
  openapiAdmin(...args: OperationArgs<"openapiAdmin">): Promise<OperationResponse<"openapiAdmin">>;
  previewSettings(...args: OperationArgs<"previewSettings">): Promise<OperationResponse<"previewSettings">>;
  promoteAdminModel(...args: OperationArgs<"promoteAdminModel">): Promise<OperationResponse<"promoteAdminModel">>;
  putDestination(...args: OperationArgs<"putDestination">): Promise<OperationResponse<"putDestination">>;
  putSpeakerSource(...args: OperationArgs<"putSpeakerSource">): Promise<OperationResponse<"putSpeakerSource">>;
  putTenantSettings(...args: OperationArgs<"putTenantSettings">): Promise<OperationResponse<"putTenantSettings">>;
  recordAdminModelEvaluation(...args: OperationArgs<"recordAdminModelEvaluation">): Promise<OperationResponse<"recordAdminModelEvaluation">>;
  rejectTenantSignup(...args: OperationArgs<"rejectTenantSignup">): Promise<OperationResponse<"rejectTenantSignup">>;
  restoreSettings(...args: OperationArgs<"restoreSettings">): Promise<OperationResponse<"restoreSettings">>;
  revokeAdminCredential(...args: OperationArgs<"revokeAdminCredential">): Promise<OperationResponse<"revokeAdminCredential">>;
  revokeKey(...args: OperationArgs<"revokeKey">): Promise<OperationResponse<"revokeKey">>;
  revokeOAuthClient(...args: OperationArgs<"revokeOAuthClient">): Promise<OperationResponse<"revokeOAuthClient">>;
  revokeTenantInvite(...args: OperationArgs<"revokeTenantInvite">): Promise<OperationResponse<"revokeTenantInvite">>;
  revokeWorkerKey(...args: OperationArgs<"revokeWorkerKey">): Promise<OperationResponse<"revokeWorkerKey">>;
  rollbackAdminModel(...args: OperationArgs<"rollbackAdminModel">): Promise<OperationResponse<"rollbackAdminModel">>;
  rotateAdminCredential(...args: OperationArgs<"rotateAdminCredential">): Promise<OperationResponse<"rotateAdminCredential">>;
  rotateKey(...args: OperationArgs<"rotateKey">): Promise<OperationResponse<"rotateKey">>;
  rotateOAuthClient(...args: OperationArgs<"rotateOAuthClient">): Promise<OperationResponse<"rotateOAuthClient">>;
  rotateWorkerKey(...args: OperationArgs<"rotateWorkerKey">): Promise<OperationResponse<"rotateWorkerKey">>;
  saveSettings(...args: OperationArgs<"saveSettings">): Promise<OperationResponse<"saveSettings">>;
  setAdminBudgetAlerts(...args: OperationArgs<"setAdminBudgetAlerts">): Promise<OperationResponse<"setAdminBudgetAlerts">>;
  setAdminSpendLimit(...args: OperationArgs<"setAdminSpendLimit">): Promise<OperationResponse<"setAdminSpendLimit">>;
  setAdminSpendPeriod(...args: OperationArgs<"setAdminSpendPeriod">): Promise<OperationResponse<"setAdminSpendPeriod">>;
  setQuota(...args: OperationArgs<"setQuota">): Promise<OperationResponse<"setQuota">>;
  suspendTenant(...args: OperationArgs<"suspendTenant">): Promise<OperationResponse<"suspendTenant">>;
  updateAdminCredential(...args: OperationArgs<"updateAdminCredential">): Promise<OperationResponse<"updateAdminCredential">>;
  updateAdminSpendDefaults(...args: OperationArgs<"updateAdminSpendDefaults">): Promise<OperationResponse<"updateAdminSpendDefaults">>;
  updateApp(...args: OperationArgs<"updateApp">): Promise<OperationResponse<"updateApp">>;
  updateKey(...args: OperationArgs<"updateKey">): Promise<OperationResponse<"updateKey">>;
  updateOidcIdentity(...args: OperationArgs<"updateOidcIdentity">): Promise<OperationResponse<"updateOidcIdentity">>;
  updateQuota(...args: OperationArgs<"updateQuota">): Promise<OperationResponse<"updateQuota">>;
  updateTenant(...args: OperationArgs<"updateTenant">): Promise<OperationResponse<"updateTenant">>;
  updateWorkerKey(...args: OperationArgs<"updateWorkerKey">): Promise<OperationResponse<"updateWorkerKey">>;
}

type PathValues = Record<string, unknown> | undefined;
type QueryValues = Record<string, unknown> | undefined;

function encodePath(template: string, values: PathValues): string {
  return template.replace(/\{([^}]+)\}/g, (_match, name: string) => {
    const value = values?.[name];
    if (value === undefined || value === null || value === "") {
      throw new Error(`Missing required path parameter ${name}`);
    }
    return encodeURIComponent(String(value));
  });
}

function encodeQuery(values: QueryValues): string {
  const search = new URLSearchParams();
  for (const [name, value] of Object.entries(values ?? {})) {
    if (value === undefined || value === null) continue;
    if (Array.isArray(value)) {
      for (const item of value) search.append(name, String(item));
    } else {
      search.append(name, String(value));
    }
  }
  const query = search.toString();
  return query ? `?${query}` : "";
}

async function executeOperation<K extends AdminOperationId>(
  options: GeneratedClientOptions,
  operationId: K,
  request?: OperationRequest<K>,
): Promise<OperationResponse<K>> {
  const metadata: OperationMetadata = operations[operationId];
  if (metadata.websocket) {
    throw new Error(`Operation ${operationId} requires a WebSocket connection`);
  }
  const input = request as
    | {
        path?: PathValues;
        query?: QueryValues;
        body?: unknown;
        headers?: HeadersInit;
        signal?: AbortSignal;
      }
    | undefined;
  const url = `${options.baseUrl.replace(/\/$/, "")}${encodePath(metadata.path, input?.path)}${encodeQuery(input?.query)}`;
  const headers = new Headers(options.headers);
  new Headers(input?.headers).forEach((value, name) => headers.set(name, value));
  let body: BodyInit | undefined;
  if (input?.body !== undefined) {
    if (metadata.requestContentType === "application/json") {
      body = JSON.stringify(input.body);
      if (!headers.has("content-type")) headers.set("content-type", "application/json");
    } else if (metadata.requestContentType) {
      body = input.body as BodyInit;
      if (!headers.has("content-type")) headers.set("content-type", metadata.requestContentType);
    }
  }
  const fetchImpl = options.fetch ?? globalThis.fetch;
  if (!fetchImpl) throw new Error("No fetch implementation available");
  const response = await fetchImpl(url, {
    method: metadata.method,
    headers,
    body,
    signal: input?.signal,
  });
  if (!response.ok && response.status !== 304) {
    void response.body?.cancel().catch(() => {});
    throw new Error(`SAP returned HTTP ${response.status}`);
  }
  if (metadata.successStatus === 204 || metadata.responseContentType === null) {
    await response.body?.cancel().catch(() => {});
    return undefined as OperationResponse<K>;
  }
  if (metadata.responseContentType === "application/json") {
    return (await response.json()) as OperationResponse<K>;
  }
  return response as OperationResponse<K>;
}

export function createGeneratedClient(options: GeneratedClientOptions): GeneratedClient {
  return {
    activateTenant: (...args) => executeOperation(options, "activateTenant", ...args),
    allowDestination: (...args) => executeOperation(options, "allowDestination", ...args),
    allowSpeakerSource: (...args) => executeOperation(options, "allowSpeakerSource", ...args),
    approveTenantSignup: (...args) => executeOperation(options, "approveTenantSignup", ...args),
    bindOidcIdentity: (...args) => executeOperation(options, "bindOidcIdentity", ...args),
    clearAdminEmailSuppression: (...args) => executeOperation(options, "clearAdminEmailSuppression", ...args),
    createAdminCredential: (...args) => executeOperation(options, "createAdminCredential", ...args),
    createApp: (...args) => executeOperation(options, "createApp", ...args),
    createAppKey: (...args) => executeOperation(options, "createAppKey", ...args),
    createOAuthClient: (...args) => executeOperation(options, "createOAuthClient", ...args),
    createTenant: (...args) => executeOperation(options, "createTenant", ...args),
    createTenantInvite: (...args) => executeOperation(options, "createTenantInvite", ...args),
    createTenantKey: (...args) => executeOperation(options, "createTenantKey", ...args),
    createWorkerKey: (...args) => executeOperation(options, "createWorkerKey", ...args),
    deleteApp: (...args) => executeOperation(options, "deleteApp", ...args),
    deleteDestination: (...args) => executeOperation(options, "deleteDestination", ...args),
    deleteOidcIdentity: (...args) => executeOperation(options, "deleteOidcIdentity", ...args),
    deleteQuota: (...args) => executeOperation(options, "deleteQuota", ...args),
    deleteSpeakerSource: (...args) => executeOperation(options, "deleteSpeakerSource", ...args),
    deleteTenant: (...args) => executeOperation(options, "deleteTenant", ...args),
    deleteTenantSettings: (...args) => executeOperation(options, "deleteTenantSettings", ...args),
    exportSettings: (...args) => executeOperation(options, "exportSettings", ...args),
    getAdminBudgetAlerts: (...args) => executeOperation(options, "getAdminBudgetAlerts", ...args),
    getAdminClusterState: (...args) => executeOperation(options, "getAdminClusterState", ...args),
    getAdminCredential: (...args) => executeOperation(options, "getAdminCredential", ...args),
    getAdminEmailStats: (...args) => executeOperation(options, "getAdminEmailStats", ...args),
    getAdminJob: (...args) => executeOperation(options, "getAdminJob", ...args),
    getAdminModel: (...args) => executeOperation(options, "getAdminModel", ...args),
    getAdminPerformance: (...args) => executeOperation(options, "getAdminPerformance", ...args),
    getAdminSpendDefaults: (...args) => executeOperation(options, "getAdminSpendDefaults", ...args),
    getAdminSpendLimit: (...args) => executeOperation(options, "getAdminSpendLimit", ...args),
    getApp: (...args) => executeOperation(options, "getApp", ...args),
    getDestination: (...args) => executeOperation(options, "getDestination", ...args),
    getKey: (...args) => executeOperation(options, "getKey", ...args),
    getOAuthClient: (...args) => executeOperation(options, "getOAuthClient", ...args),
    getOidcIdentity: (...args) => executeOperation(options, "getOidcIdentity", ...args),
    getQuota: (...args) => executeOperation(options, "getQuota", ...args),
    getSettings: (...args) => executeOperation(options, "getSettings", ...args),
    getSettingsStatus: (...args) => executeOperation(options, "getSettingsStatus", ...args),
    getSettingsVersion: (...args) => executeOperation(options, "getSettingsVersion", ...args),
    getSpeakerSource: (...args) => executeOperation(options, "getSpeakerSource", ...args),
    getTenant: (...args) => executeOperation(options, "getTenant", ...args),
    getTenantSettings: (...args) => executeOperation(options, "getTenantSettings", ...args),
    getWorkerKey: (...args) => executeOperation(options, "getWorkerKey", ...args),
    listAdminAudit: (...args) => executeOperation(options, "listAdminAudit", ...args),
    listAdminBudgetAlertHistory: (...args) => executeOperation(options, "listAdminBudgetAlertHistory", ...args),
    listAdminCosts: (...args) => executeOperation(options, "listAdminCosts", ...args),
    listAdminCredentials: (...args) => executeOperation(options, "listAdminCredentials", ...args),
    listAdminEmailSuppressions: (...args) => executeOperation(options, "listAdminEmailSuppressions", ...args),
    listAdminJobs: (...args) => executeOperation(options, "listAdminJobs", ...args),
    listAdminMachineCosts: (...args) => executeOperation(options, "listAdminMachineCosts", ...args),
    listAdminModelAudit: (...args) => executeOperation(options, "listAdminModelAudit", ...args),
    listAdminModelEvaluations: (...args) => executeOperation(options, "listAdminModelEvaluations", ...args),
    listAdminModels: (...args) => executeOperation(options, "listAdminModels", ...args),
    listAdminModelShadows: (...args) => executeOperation(options, "listAdminModelShadows", ...args),
    listAdminModelVersions: (...args) => executeOperation(options, "listAdminModelVersions", ...args),
    listAdminOverheadCosts: (...args) => executeOperation(options, "listAdminOverheadCosts", ...args),
    listAdminUsage: (...args) => executeOperation(options, "listAdminUsage", ...args),
    listAdminWorkers: (...args) => executeOperation(options, "listAdminWorkers", ...args),
    listAdminWorkQueues: (...args) => executeOperation(options, "listAdminWorkQueues", ...args),
    listAppKeys: (...args) => executeOperation(options, "listAppKeys", ...args),
    listApps: (...args) => executeOperation(options, "listApps", ...args),
    listDestinations: (...args) => executeOperation(options, "listDestinations", ...args),
    listKeys: (...args) => executeOperation(options, "listKeys", ...args),
    listOAuthClients: (...args) => executeOperation(options, "listOAuthClients", ...args),
    listOidcIdentities: (...args) => executeOperation(options, "listOidcIdentities", ...args),
    listQuotas: (...args) => executeOperation(options, "listQuotas", ...args),
    listSettingsHistory: (...args) => executeOperation(options, "listSettingsHistory", ...args),
    listSpeakerSources: (...args) => executeOperation(options, "listSpeakerSources", ...args),
    listTenantInvites: (...args) => executeOperation(options, "listTenantInvites", ...args),
    listTenantKeys: (...args) => executeOperation(options, "listTenantKeys", ...args),
    listTenants: (...args) => executeOperation(options, "listTenants", ...args),
    listWorkerKeys: (...args) => executeOperation(options, "listWorkerKeys", ...args),
    openapiAdmin: (...args) => executeOperation(options, "openapiAdmin", ...args),
    previewSettings: (...args) => executeOperation(options, "previewSettings", ...args),
    promoteAdminModel: (...args) => executeOperation(options, "promoteAdminModel", ...args),
    putDestination: (...args) => executeOperation(options, "putDestination", ...args),
    putSpeakerSource: (...args) => executeOperation(options, "putSpeakerSource", ...args),
    putTenantSettings: (...args) => executeOperation(options, "putTenantSettings", ...args),
    recordAdminModelEvaluation: (...args) => executeOperation(options, "recordAdminModelEvaluation", ...args),
    rejectTenantSignup: (...args) => executeOperation(options, "rejectTenantSignup", ...args),
    restoreSettings: (...args) => executeOperation(options, "restoreSettings", ...args),
    revokeAdminCredential: (...args) => executeOperation(options, "revokeAdminCredential", ...args),
    revokeKey: (...args) => executeOperation(options, "revokeKey", ...args),
    revokeOAuthClient: (...args) => executeOperation(options, "revokeOAuthClient", ...args),
    revokeTenantInvite: (...args) => executeOperation(options, "revokeTenantInvite", ...args),
    revokeWorkerKey: (...args) => executeOperation(options, "revokeWorkerKey", ...args),
    rollbackAdminModel: (...args) => executeOperation(options, "rollbackAdminModel", ...args),
    rotateAdminCredential: (...args) => executeOperation(options, "rotateAdminCredential", ...args),
    rotateKey: (...args) => executeOperation(options, "rotateKey", ...args),
    rotateOAuthClient: (...args) => executeOperation(options, "rotateOAuthClient", ...args),
    rotateWorkerKey: (...args) => executeOperation(options, "rotateWorkerKey", ...args),
    saveSettings: (...args) => executeOperation(options, "saveSettings", ...args),
    setAdminBudgetAlerts: (...args) => executeOperation(options, "setAdminBudgetAlerts", ...args),
    setAdminSpendLimit: (...args) => executeOperation(options, "setAdminSpendLimit", ...args),
    setAdminSpendPeriod: (...args) => executeOperation(options, "setAdminSpendPeriod", ...args),
    setQuota: (...args) => executeOperation(options, "setQuota", ...args),
    suspendTenant: (...args) => executeOperation(options, "suspendTenant", ...args),
    updateAdminCredential: (...args) => executeOperation(options, "updateAdminCredential", ...args),
    updateAdminSpendDefaults: (...args) => executeOperation(options, "updateAdminSpendDefaults", ...args),
    updateApp: (...args) => executeOperation(options, "updateApp", ...args),
    updateKey: (...args) => executeOperation(options, "updateKey", ...args),
    updateOidcIdentity: (...args) => executeOperation(options, "updateOidcIdentity", ...args),
    updateQuota: (...args) => executeOperation(options, "updateQuota", ...args),
    updateTenant: (...args) => executeOperation(options, "updateTenant", ...args),
    updateWorkerKey: (...args) => executeOperation(options, "updateWorkerKey", ...args),
  };
}
