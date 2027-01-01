import { readFile, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const snapshotPath = resolve(root, "openapi/admin.json");
const apiTypesPath = resolve(root, "src/api-types.ts");
const outputPath = resolve(root, "src/generated.ts");
const methods = ["get", "put", "post", "delete", "options", "head", "patch", "trace"];

const document = JSON.parse(await readFile(snapshotPath, "utf8"));
const apiTypes = await readFile(apiTypesPath, "utf8");
const apiOperationBlock = apiTypes.match(/export interface operations \{([\s\S]*?)\n\}/);
if (!apiOperationBlock) throw new Error("api-types.ts is missing the operations interface");
const apiOperationIds = new Set(
  [...apiOperationBlock[1].matchAll(/^ {4}([A-Za-z0-9_]+): \{$/gm)].map((match) => match[1]),
);

const operations = [];
for (const [path, item] of Object.entries(document.paths ?? {})) {
  for (const method of methods) {
    const operation = item[method];
    if (!operation) continue;
    const parameters = operation.parameters ?? [];
    const requestContent = operation.requestBody?.content ?? {};
    const websocket = operation["x-websocket"] === true;
    const successStatus = websocket
      ? "101"
      : (Object.keys(operation.responses ?? {}).find((status) => /^2\d\d$/.test(status)) ??
        "200");
    const successResponse = operation.responses?.[successStatus];
    operations.push({
      operationId: operation.operationId,
      method: method.toUpperCase(),
      path,
      summary: operation.summary ?? "",
      tag: operation.tags?.[0] ?? "",
      pathParams: parameters
        .filter((parameter) => parameter.in === "path")
        .map((parameter) => parameter.name),
      queryParams: parameters
        .filter((parameter) => parameter.in === "query")
        .map((parameter) => parameter.name),
      headerParams: parameters
        .filter((parameter) => parameter.in === "header")
        .map((parameter) => parameter.name),
      hasRequestBody: Object.keys(requestContent).length > 0,
      requestContentType: Object.keys(requestContent)[0] ?? null,
      responseContentType: Object.keys(successResponse?.content ?? {})[0] ?? null,
      successStatus: Number(successStatus),
      websocket,
    });
  }
}

operations.sort((left, right) => left.operationId.localeCompare(right.operationId));
if (new Set(operations.map((operation) => operation.operationId)).size !== operations.length) {
  throw new Error("OpenAPI operationId values must be unique");
}
for (const operation of operations) {
  if (!apiOperationIds.has(operation.operationId)) {
    throw new Error(
      `api-types.ts is missing operation ${operation.operationId}; run generate:api first`,
    );
  }
}
if (apiOperationIds.size !== operations.length) {
  throw new Error("api-types.ts operations are out of sync with openapi/public.json; run generate:api first");
}

const metadata = operations
  .map(
    (operation) => `  ${operation.operationId}: {
    operationId: ${JSON.stringify(operation.operationId)},
    method: ${JSON.stringify(operation.method)},
    path: ${JSON.stringify(operation.path)},
    summary: ${JSON.stringify(operation.summary)},
    tag: ${JSON.stringify(operation.tag)},
    pathParams: ${JSON.stringify(operation.pathParams).replaceAll(",", ", ")},
    queryParams: ${JSON.stringify(operation.queryParams).replaceAll(",", ", ")},
    headerParams: ${JSON.stringify(operation.headerParams).replaceAll(",", ", ")},
    hasRequestBody: ${operation.hasRequestBody},
    requestContentType: ${JSON.stringify(operation.requestContentType)},
    responseContentType: ${JSON.stringify(operation.responseContentType)},
    successStatus: ${operation.successStatus},
    websocket: ${operation.websocket},
  },`,
  )
  .join("\n");

const clientMethods = operations
  .map(
    (operation) =>
      `  ${operation.operationId}(...args: OperationArgs<${JSON.stringify(operation.operationId)}>): Promise<OperationResponse<${JSON.stringify(operation.operationId)}>>;`,
  )
  .join("\n");

const clientImplementations = operations
  .map(
    (operation) =>
      `    ${operation.operationId}: (...args) => executeOperation(options, ${JSON.stringify(operation.operationId)}, ...args),`,
  )
  .join("\n");

const source = `/**
 * Generated low-level SAP admin operations from openapi/admin.json.
 * Run \`bun run generate:client\` to regenerate. Do not edit directly.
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
    throw new Error(\`SAP returned HTTP \${response.status}\`);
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
${metadata}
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
${clientMethods}
}

type PathValues = Record<string, unknown> | undefined;
type QueryValues = Record<string, unknown> | undefined;

function encodePath(template: string, values: PathValues): string {
  return template.replace(/\\{([^}]+)\\}/g, (_match, name: string) => {
    const value = values?.[name];
    if (value === undefined || value === null || value === "") {
      throw new Error(\`Missing required path parameter \${name}\`);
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
  return query ? \`?\${query}\` : "";
}

async function executeOperation<K extends AdminOperationId>(
  options: GeneratedClientOptions,
  operationId: K,
  request?: OperationRequest<K>,
): Promise<OperationResponse<K>> {
  const metadata: OperationMetadata = operations[operationId];
  if (metadata.websocket) {
    throw new Error(\`Operation \${operationId} requires a WebSocket connection\`);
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
  const url = \`\${options.baseUrl.replace(/\\/$/, "")}\${encodePath(metadata.path, input?.path)}\${encodeQuery(input?.query)}\`;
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
    throw new Error(\`SAP returned HTTP \${response.status}\`);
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
${clientImplementations}
  };
}
`;

await writeFile(outputPath, source);
console.log(`Wrote ${outputPath} with ${operations.length} operations`);
