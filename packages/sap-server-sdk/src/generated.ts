/**
 * Generated low-level SAP operations from openapi/public.json.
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

export type PublicOperationId = keyof ApiOperations;

export type PathParamsFor<K extends PublicOperationId> = NonNullable<ApiOperations[K]["parameters"]["path"]>;
export type QueryParamsFor<K extends PublicOperationId> = NonNullable<ApiOperations[K]["parameters"]["query"]>;
type JsonRequestBody<K extends PublicOperationId> =
  ApiOperations[K] extends { requestBody: { content: { "application/json": infer Body } } } ? Body : never;
type BinaryRequestBody<K extends PublicOperationId> =
  ApiOperations[K] extends { requestBody: { content: Record<string, unknown> } }
    ? "application/json" extends keyof ApiOperations[K]["requestBody"]["content"]
      ? never
      : BodyInit
    : never;
export type RequestBodyFor<K extends PublicOperationId> =
  [JsonRequestBody<K>] extends [never] ? BinaryRequestBody<K> : JsonRequestBody<K>;
type JsonResponseBody<K extends PublicOperationId> =
  ApiOperations[K] extends { responses: infer Responses }
    ? {
        [Status in keyof Responses]: Responses[Status] extends {
          content: { "application/json": infer Body };
        }
          ? Body
          : never;
      }[keyof Responses]
    : never;
export type OperationResponse<K extends PublicOperationId> =
  (typeof operations)[K]["websocket"] extends true
    ? never
    : (typeof operations)[K]["responseContentType"] extends "application/json"
      ? JsonResponseBody<K>
      : (typeof operations)[K]["responseContentType"] extends string
        ? Response
        : void;

type RequiresRequest<K extends PublicOperationId> = [PathParamsFor<K>] extends [never]
  ? [RequestBodyFor<K>] extends [never]
    ? false
    : true
  : true;

export type OperationRequest<K extends PublicOperationId> =
  ([PathParamsFor<K>] extends [never] ? { path?: never } : { path: PathParamsFor<K> }) &
    ([QueryParamsFor<K>] extends [never] ? { query?: never } : { query?: QueryParamsFor<K> }) &
    ([RequestBodyFor<K>] extends [never] ? { body?: never } : { body: RequestBodyFor<K> }) & {
      headers?: HeadersInit;
      signal?: AbortSignal;
    };

export type OperationArgs<K extends PublicOperationId> = RequiresRequest<K> extends true
  ? [request: OperationRequest<K>]
  : [request?: OperationRequest<K>];

export interface OperationMetadata {
  readonly operationId: PublicOperationId;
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
  addSpeakerSample: {
    operationId: "addSpeakerSample",
    method: "POST",
    path: "/v1/speakers/{speaker_id}/samples",
    summary: "Add a speaker sample",
    tag: "speakers",
    pathParams: ["speaker_id"],
    queryParams: ["destination"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/octet-stream",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  approveClientMetadataDocument: {
    operationId: "approveClientMetadataDocument",
    method: "POST",
    path: "/v1/apps/{app_id}/oauth-client-metadata",
    summary: "Approve a client ID metadata document URL for an app",
    tag: "apps",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  attachConversationStream: {
    operationId: "attachConversationStream",
    method: "GET",
    path: "/v1/conversations/{conversation_id}/stream",
    summary: "Attach the conversation WebSocket",
    tag: "conversations",
    pathParams: ["conversation_id"],
    queryParams: ["ticket"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 101,
    websocket: true,
  },
  attachSessionStream: {
    operationId: "attachSessionStream",
    method: "GET",
    path: "/v1/sessions/{session_id}/stream",
    summary: "Attach the session WebSocket",
    tag: "sessions",
    pathParams: ["session_id"],
    queryParams: ["after", "ticket"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 101,
    websocket: true,
  },
  cancelTts: {
    operationId: "cancelTts",
    method: "POST",
    path: "/v1/tts/stream/{request_id}/cancel",
    summary: "Cancel synthesis",
    tag: "tts",
    pathParams: ["request_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 204,
    websocket: false,
  },
  clusterMetrics: {
    operationId: "clusterMetrics",
    method: "GET",
    path: "/v1/cluster/metrics",
    summary: "Read per-model cluster metrics",
    tag: "system",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 200,
    websocket: false,
  },
  confirmEmailVerification: {
    operationId: "confirmEmailVerification",
    method: "POST",
    path: "/v1/email/verifications/confirm",
    summary: "Verify an email address with a single-use token",
    tag: "email",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createApp: {
    operationId: "createApp",
    method: "POST",
    path: "/v1/apps",
    summary: "Create an app for the tenant",
    tag: "apps",
    pathParams: [],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createAppKey: {
    operationId: "createAppKey",
    method: "POST",
    path: "/v1/apps/{app_id}/keys",
    summary: "Create an app API key",
    tag: "apps",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createAppOAuthClient: {
    operationId: "createAppOAuthClient",
    method: "POST",
    path: "/v1/apps/{app_id}/oauth-clients",
    summary: "Register an OAuth client for an app",
    tag: "apps",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createConversation: {
    operationId: "createConversation",
    method: "POST",
    path: "/v1/conversations",
    summary: "Create a conversation",
    tag: "conversations",
    pathParams: [],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createConversationGrant: {
    operationId: "createConversationGrant",
    method: "POST",
    path: "/v1/conversations/{conversation_id}/grants",
    summary: "Create a conversation grant",
    tag: "grants",
    pathParams: ["conversation_id"],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createEmailContact: {
    operationId: "createEmailContact",
    method: "POST",
    path: "/v1/contacts",
    summary: "Add a tenant email contact",
    tag: "email",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 201,
    websocket: false,
  },
  createJob: {
    operationId: "createJob",
    method: "POST",
    path: "/v1/jobs",
    summary: "Create a transcription job",
    tag: "jobs",
    pathParams: [],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createLiveTicket: {
    operationId: "createLiveTicket",
    method: "POST",
    path: "/v1/live-tickets",
    summary: "Create a single-use WebSocket ticket",
    tag: "grants",
    pathParams: [],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createRecording: {
    operationId: "createRecording",
    method: "POST",
    path: "/v1/recordings",
    summary: "Create a recording",
    tag: "recordings",
    pathParams: [],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createRecordingGrant: {
    operationId: "createRecordingGrant",
    method: "POST",
    path: "/v1/recordings/{recording_id}/grants",
    summary: "Create a resource grant",
    tag: "grants",
    pathParams: ["recording_id"],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createRegistrationToken: {
    operationId: "createRegistrationToken",
    method: "POST",
    path: "/v1/apps/{app_id}/registration-tokens",
    summary: "Create an OAuth dynamic registration token for an app",
    tag: "apps",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createSession: {
    operationId: "createSession",
    method: "POST",
    path: "/v1/sessions",
    summary: "Create a live session",
    tag: "sessions",
    pathParams: [],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createSpeaker: {
    operationId: "createSpeaker",
    method: "POST",
    path: "/v1/speakers",
    summary: "Create a speaker",
    tag: "speakers",
    pathParams: [],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createSpeakerGrant: {
    operationId: "createSpeakerGrant",
    method: "POST",
    path: "/v1/speakers/{speaker_id}/grants",
    summary: "Create a speaker grant",
    tag: "grants",
    pathParams: ["speaker_id"],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createTtsGrant: {
    operationId: "createTtsGrant",
    method: "POST",
    path: "/v1/tts/requests/{request_id}/grants",
    summary: "Create a TTS request grant",
    tag: "grants",
    pathParams: ["request_id"],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createTtsResource: {
    operationId: "createTtsResource",
    method: "POST",
    path: "/v1/tts/requests",
    summary: "Create a grant-addressable TTS request",
    tag: "tts",
    pathParams: [],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createTurn: {
    operationId: "createTurn",
    method: "POST",
    path: "/v1/conversations/{conversation_id}/turns",
    summary: "Create a conversation turn",
    tag: "conversations",
    pathParams: ["conversation_id"],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  createWebhookEndpoint: {
    operationId: "createWebhookEndpoint",
    method: "POST",
    path: "/v1/webhook-endpoints",
    summary: "Create a webhook destination",
    tag: "webhooks",
    pathParams: [],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 201,
    websocket: false,
  },
  deleteApp: {
    operationId: "deleteApp",
    method: "DELETE",
    path: "/v1/apps/{app_id}",
    summary: "Delete an app and its content after explicit confirmation",
    tag: "apps",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  deleteEmailContact: {
    operationId: "deleteEmailContact",
    method: "DELETE",
    path: "/v1/contacts/{contact_id}",
    summary: "Delete a tenant email contact",
    tag: "email",
    pathParams: ["contact_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  deleteRecording: {
    operationId: "deleteRecording",
    method: "DELETE",
    path: "/v1/recordings/{recording_id}",
    summary: "Delete a recording",
    tag: "recordings",
    pathParams: ["recording_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 204,
    websocket: false,
  },
  deleteRegisteredOAuthClient: {
    operationId: "deleteRegisteredOAuthClient",
    method: "DELETE",
    path: "/oauth/register/{client_id}",
    summary: "Revoke a dynamically registered OAuth client (RFC 7592)",
    tag: "oauth",
    pathParams: ["client_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 204,
    websocket: false,
  },
  deleteSpeaker: {
    operationId: "deleteSpeaker",
    method: "DELETE",
    path: "/v1/speakers/{speaker_id}",
    summary: "Delete a speaker",
    tag: "speakers",
    pathParams: ["speaker_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 204,
    websocket: false,
  },
  deleteSpeakerSample: {
    operationId: "deleteSpeakerSample",
    method: "DELETE",
    path: "/v1/speakers/{speaker_id}/samples/{sample_id}",
    summary: "Delete a speaker sample",
    tag: "speakers",
    pathParams: ["speaker_id", "sample_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 204,
    websocket: false,
  },
  deleteWebhookEndpoint: {
    operationId: "deleteWebhookEndpoint",
    method: "DELETE",
    path: "/v1/webhook-endpoints/{endpoint_id}",
    summary: "Delete a webhook destination",
    tag: "webhooks",
    pathParams: ["endpoint_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 204,
    websocket: false,
  },
  finalizeRecording: {
    operationId: "finalizeRecording",
    method: "POST",
    path: "/v1/recordings/{recording_id}/finalize",
    summary: "Finalize a recording",
    tag: "recordings",
    pathParams: ["recording_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getApp: {
    operationId: "getApp",
    method: "GET",
    path: "/v1/apps/{app_id}",
    summary: "Read one of the tenant's apps",
    tag: "apps",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getAppDeletionImpact: {
    operationId: "getAppDeletionImpact",
    method: "GET",
    path: "/v1/apps/{app_id}/deletion-impact",
    summary: "Explain what deleting an app removes",
    tag: "apps",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getAppKey: {
    operationId: "getAppKey",
    method: "GET",
    path: "/v1/apps/{app_id}/keys/{key_id}",
    summary: "Read an app API key without its secret",
    tag: "apps",
    pathParams: ["app_id", "key_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getAppOAuthClient: {
    operationId: "getAppOAuthClient",
    method: "GET",
    path: "/v1/apps/{app_id}/oauth-clients/{client_id}",
    summary: "Read an app OAuth client without secrets",
    tag: "apps",
    pathParams: ["app_id", "client_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getBudgetAlerts: {
    operationId: "getBudgetAlerts",
    method: "GET",
    path: "/v1/budget-alerts",
    summary: "Get tenant budget alert settings, active state, and current spend",
    tag: "billing",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getContactPreferences: {
    operationId: "getContactPreferences",
    method: "GET",
    path: "/v1/contacts/{contact_id}/preferences",
    summary: "Get tenant contact message preferences",
    tag: "email",
    pathParams: ["contact_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getConversation: {
    operationId: "getConversation",
    method: "GET",
    path: "/v1/conversations/{conversation_id}",
    summary: "Get a conversation",
    tag: "conversations",
    pathParams: ["conversation_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getCosts: {
    operationId: "getCosts",
    method: "GET",
    path: "/v1/costs",
    summary: "Read tenant costs",
    tag: "reporting",
    pathParams: [],
    queryParams: ["from", "to", "recorded_from", "recorded_to", "app_id", "user_id", "user_reference", "recording_id", "resource_type", "operation", "adjustments_only", "step", "group_by", "limit", "cursor", "format"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getJob: {
    operationId: "getJob",
    method: "GET",
    path: "/v1/jobs/{job_id}",
    summary: "Get a job",
    tag: "jobs",
    pathParams: ["job_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getLimits: {
    operationId: "getLimits",
    method: "GET",
    path: "/v1/limits",
    summary: "Read tenant, app, and user limits with current use",
    tag: "limits",
    pathParams: [],
    queryParams: ["app_id", "user_ref"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getModelFile: {
    operationId: "getModelFile",
    method: "GET",
    path: "/v1/models/{model_id}/files/{file_name}",
    summary: "Download a model file",
    tag: "models",
    pathParams: ["model_id", "file_name"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/octet-stream",
    successStatus: 200,
    websocket: false,
  },
  getRecording: {
    operationId: "getRecording",
    method: "GET",
    path: "/v1/recordings/{recording_id}",
    summary: "Get a recording",
    tag: "recordings",
    pathParams: ["recording_id"],
    queryParams: ["include_echo"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getRecordingAudio: {
    operationId: "getRecordingAudio",
    method: "GET",
    path: "/v1/recordings/{recording_id}/audio",
    summary: "Read or download recording audio",
    tag: "recordings",
    pathParams: ["recording_id"],
    queryParams: ["stream_id", "channel_index"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/octet-stream",
    successStatus: 200,
    websocket: false,
  },
  getRecordingCost: {
    operationId: "getRecordingCost",
    method: "GET",
    path: "/v1/recordings/{recording_id}/cost",
    summary: "Read a recording's cost and finality",
    tag: "reporting",
    pathParams: ["recording_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getRecordingTranscript: {
    operationId: "getRecordingTranscript",
    method: "GET",
    path: "/v1/recordings/{recording_id}/transcript",
    summary: "Get a canonical transcript",
    tag: "transcripts",
    pathParams: ["recording_id"],
    queryParams: ["include_echo"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getRegisteredOAuthClient: {
    operationId: "getRegisteredOAuthClient",
    method: "GET",
    path: "/oauth/register/{client_id}",
    summary: "Read a dynamically registered OAuth client (RFC 7592)",
    tag: "oauth",
    pathParams: ["client_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getRegistrationToken: {
    operationId: "getRegistrationToken",
    method: "GET",
    path: "/v1/apps/{app_id}/registration-tokens/{token_id}",
    summary: "Read an app OAuth registration token without its value",
    tag: "apps",
    pathParams: ["app_id", "token_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getSession: {
    operationId: "getSession",
    method: "GET",
    path: "/v1/sessions/{session_id}",
    summary: "Get a session",
    tag: "sessions",
    pathParams: ["session_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getSessionTranscript: {
    operationId: "getSessionTranscript",
    method: "GET",
    path: "/v1/sessions/{session_id}/transcript",
    summary: "Get a session transcript",
    tag: "sessions",
    pathParams: ["session_id"],
    queryParams: ["include_echo"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getSpeaker: {
    operationId: "getSpeaker",
    method: "GET",
    path: "/v1/speakers/{speaker_id}",
    summary: "Get a speaker",
    tag: "speakers",
    pathParams: ["speaker_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getSpendLimit: {
    operationId: "getSpendLimit",
    method: "GET",
    path: "/v1/spend-limit",
    summary: "Get the tenant spend limit, reset period, and current spend",
    tag: "billing",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  getUsage: {
    operationId: "getUsage",
    method: "GET",
    path: "/v1/usage",
    summary: "Read tenant usage",
    tag: "reporting",
    pathParams: [],
    queryParams: ["from", "to", "recorded_from", "recorded_to", "app_id", "user_id", "user_reference", "recording_id", "resource_type", "operation", "adjustments_only", "step", "group_by", "limit", "cursor", "format"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  health: {
    operationId: "health",
    method: "GET",
    path: "/health",
    summary: "Check server health",
    tag: "system",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 200,
    websocket: false,
  },
  listAppDestinations: {
    operationId: "listAppDestinations",
    method: "GET",
    path: "/v1/apps/{app_id}/destinations",
    summary: "List storage destinations an app may use",
    tag: "apps",
    pathParams: ["app_id"],
    queryParams: ["limit", "cursor"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAppKeys: {
    operationId: "listAppKeys",
    method: "GET",
    path: "/v1/apps/{app_id}/keys",
    summary: "List an app's API keys",
    tag: "apps",
    pathParams: ["app_id"],
    queryParams: ["limit", "cursor"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAppOAuthClients: {
    operationId: "listAppOAuthClients",
    method: "GET",
    path: "/v1/apps/{app_id}/oauth-clients",
    summary: "List an app's OAuth clients",
    tag: "apps",
    pathParams: ["app_id"],
    queryParams: ["limit", "cursor"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listApps: {
    operationId: "listApps",
    method: "GET",
    path: "/v1/apps",
    summary: "List the tenant's apps",
    tag: "apps",
    pathParams: [],
    queryParams: ["limit", "cursor"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAppSpeakerSources: {
    operationId: "listAppSpeakerSources",
    method: "GET",
    path: "/v1/apps/{app_id}/speaker-sources",
    summary: "List speaker sources an app may use",
    tag: "apps",
    pathParams: ["app_id"],
    queryParams: ["limit", "cursor"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listAuditRecords: {
    operationId: "listAuditRecords",
    method: "GET",
    path: "/v1/audit-records",
    summary: "List model audit records",
    tag: "audit",
    pathParams: [],
    queryParams: ["session_id", "model", "checksum", "override", "override_reason", "purpose", "limit"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listBudgetAlertHistory: {
    operationId: "listBudgetAlertHistory",
    method: "GET",
    path: "/v1/budget-alerts/history",
    summary: "List tenant budget alert history",
    tag: "billing",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listEmailContacts: {
    operationId: "listEmailContacts",
    method: "GET",
    path: "/v1/contacts",
    summary: "List tenant email contacts",
    tag: "email",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listManagementHistory: {
    operationId: "listManagementHistory",
    method: "GET",
    path: "/v1/management-history",
    summary: "Read the tenant's management audit history",
    tag: "apps",
    pathParams: [],
    queryParams: ["limit", "cursor"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listModels: {
    operationId: "listModels",
    method: "GET",
    path: "/v1/models",
    summary: "List model downloads",
    tag: "models",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listRecordingEvents: {
    operationId: "listRecordingEvents",
    method: "GET",
    path: "/v1/recordings/{recording_id}/events",
    summary: "List recording events",
    tag: "recordings",
    pathParams: ["recording_id"],
    queryParams: ["after", "limit"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listRecordings: {
    operationId: "listRecordings",
    method: "GET",
    path: "/v1/recordings",
    summary: "List recordings",
    tag: "recordings",
    pathParams: [],
    queryParams: ["limit", "cursor"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listRegistrationTokens: {
    operationId: "listRegistrationTokens",
    method: "GET",
    path: "/v1/apps/{app_id}/registration-tokens",
    summary: "List an app's OAuth registration tokens",
    tag: "apps",
    pathParams: ["app_id"],
    queryParams: ["limit", "cursor"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listTranscriptRevisions: {
    operationId: "listTranscriptRevisions",
    method: "GET",
    path: "/v1/recordings/{recording_id}/transcript/revisions",
    summary: "List final transcript revisions",
    tag: "transcripts",
    pathParams: ["recording_id"],
    queryParams: ["stream_id", "channel_index", "include_echo"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listWebhookDeliveries: {
    operationId: "listWebhookDeliveries",
    method: "GET",
    path: "/v1/webhook-deliveries",
    summary: "List recent webhook deliveries",
    tag: "webhooks",
    pathParams: [],
    queryParams: ["endpoint_id"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  listWebhookEndpoints: {
    operationId: "listWebhookEndpoints",
    method: "GET",
    path: "/v1/webhook-endpoints",
    summary: "List webhook destinations",
    tag: "webhooks",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  metrics: {
    operationId: "metrics",
    method: "GET",
    path: "/metrics",
    summary: "Prometheus metrics including GPU worker model health",
    tag: "system",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "text/plain",
    successStatus: 200,
    websocket: false,
  },
  oauthAuthorizationServerMetadata: {
    operationId: "oauthAuthorizationServerMetadata",
    method: "GET",
    path: "/.well-known/oauth-authorization-server",
    summary: "Fetch OAuth authorization server metadata",
    tag: "oauth",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  oauthAuthorize: {
    operationId: "oauthAuthorize",
    method: "GET",
    path: "/oauth/authorize",
    summary: "Browser redirect authorization is not supported",
    tag: "oauth",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 200,
    websocket: false,
  },
  oauthToken: {
    operationId: "oauthToken",
    method: "POST",
    path: "/oauth/token",
    summary: "Exchange client credentials for an access token",
    tag: "oauth",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/x-www-form-urlencoded",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  openapiPublic: {
    operationId: "openapiPublic",
    method: "GET",
    path: "/openapi/public.json",
    summary: "Fetch the public OpenAPI document",
    tag: "system",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  ready: {
    operationId: "ready",
    method: "GET",
    path: "/ready",
    summary: "Check server readiness",
    tag: "system",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 200,
    websocket: false,
  },
  redeliverWebhook: {
    operationId: "redeliverWebhook",
    method: "POST",
    path: "/v1/webhook-deliveries/{delivery_id}/redeliver",
    summary: "Create a fresh delivery for an event",
    tag: "webhooks",
    pathParams: ["delivery_id"],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 202,
    websocket: false,
  },
  registerOAuthClient: {
    operationId: "registerOAuthClient",
    method: "POST",
    path: "/oauth/register",
    summary: "Register an OAuth client with an RFC 7591 initial access token",
    tag: "oauth",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 201,
    websocket: false,
  },
  removeSpendLimit: {
    operationId: "removeSpendLimit",
    method: "DELETE",
    path: "/v1/spend-limit",
    summary: "Remove the tenant self-limit",
    tag: "billing",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  resendContactVerification: {
    operationId: "resendContactVerification",
    method: "POST",
    path: "/v1/contacts/{contact_id}/verify",
    summary: "Resend a contact verification link",
    tag: "email",
    pathParams: ["contact_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 202,
    websocket: false,
  },
  retranscribeRecording: {
    operationId: "retranscribeRecording",
    method: "POST",
    path: "/v1/recordings/{recording_id}/transcriptions",
    summary: "Request another transcription",
    tag: "transcripts",
    pathParams: ["recording_id"],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  revokeAppKey: {
    operationId: "revokeAppKey",
    method: "DELETE",
    path: "/v1/apps/{app_id}/keys/{key_id}",
    summary: "Revoke an app API key",
    tag: "apps",
    pathParams: ["app_id", "key_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  revokeAppOAuthClient: {
    operationId: "revokeAppOAuthClient",
    method: "DELETE",
    path: "/v1/apps/{app_id}/oauth-clients/{client_id}",
    summary: "Revoke an app OAuth client",
    tag: "apps",
    pathParams: ["app_id", "client_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  revokeGrant: {
    operationId: "revokeGrant",
    method: "DELETE",
    path: "/v1/grants/{grant_id}",
    summary: "Revoke a resource grant",
    tag: "grants",
    pathParams: ["grant_id"],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  revokeRegistrationToken: {
    operationId: "revokeRegistrationToken",
    method: "DELETE",
    path: "/v1/apps/{app_id}/registration-tokens/{token_id}",
    summary: "Revoke an app OAuth registration token",
    tag: "apps",
    pathParams: ["app_id", "token_id"],
    queryParams: ["revoke_clients"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  rotateAppKey: {
    operationId: "rotateAppKey",
    method: "POST",
    path: "/v1/apps/{app_id}/keys/{key_id}/rotate",
    summary: "Rotate an app API key with an overlap",
    tag: "apps",
    pathParams: ["app_id", "key_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  rotateAppOAuthClient: {
    operationId: "rotateAppOAuthClient",
    method: "POST",
    path: "/v1/apps/{app_id}/oauth-clients/{client_id}/rotate",
    summary: "Rotate an app OAuth client secret or signing key",
    tag: "apps",
    pathParams: ["app_id", "client_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  rotateWebhookSecret: {
    operationId: "rotateWebhookSecret",
    method: "POST",
    path: "/v1/webhook-endpoints/{endpoint_id}/rotate-secret",
    summary: "Rotate a destination signing secret",
    tag: "webhooks",
    pathParams: ["endpoint_id"],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  sendPanelEmailMessage: {
    operationId: "sendPanelEmailMessage",
    method: "POST",
    path: "/v1/email/messages",
    summary: "Send an allowlisted panel email message",
    tag: "email",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 202,
    websocket: false,
  },
  setBudgetAlerts: {
    operationId: "setBudgetAlerts",
    method: "PUT",
    path: "/v1/budget-alerts",
    summary: "Set tenant budget alert amounts",
    tag: "billing",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  setSpendLimit: {
    operationId: "setSpendLimit",
    method: "PUT",
    path: "/v1/spend-limit",
    summary: "Set or remove the tenant self-limit",
    tag: "billing",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  stopConversation: {
    operationId: "stopConversation",
    method: "POST",
    path: "/v1/conversations/{conversation_id}/stop",
    summary: "Stop a conversation",
    tag: "conversations",
    pathParams: ["conversation_id"],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 204,
    websocket: false,
  },
  streamExistingTts: {
    operationId: "streamExistingTts",
    method: "POST",
    path: "/v1/tts/requests/{request_id}/stream",
    summary: "Synthesize speech for an existing TTS request",
    tag: "tts",
    pathParams: ["request_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "audio/wav",
    successStatus: 202,
    websocket: false,
  },
  streamRecordingEvents: {
    operationId: "streamRecordingEvents",
    method: "GET",
    path: "/v1/recordings/{recording_id}/events/stream",
    summary: "Stream recording events over WebSocket",
    tag: "recordings",
    pathParams: ["recording_id"],
    queryParams: ["after", "ticket"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 101,
    websocket: true,
  },
  streamRecordingInput: {
    operationId: "streamRecordingInput",
    method: "GET",
    path: "/v1/recordings/{recording_id}/stream",
    summary: "Stream recording input over WebSocket",
    tag: "recordings",
    pathParams: ["recording_id"],
    queryParams: ["after", "ticket"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: null,
    successStatus: 101,
    websocket: true,
  },
  streamTts: {
    operationId: "streamTts",
    method: "POST",
    path: "/v1/tts/stream",
    summary: "Synthesize speech",
    tag: "tts",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "audio/wav",
    successStatus: 202,
    websocket: false,
  },
  unsubscribeEmail: {
    operationId: "unsubscribeEmail",
    method: "POST",
    path: "/v1/email/unsubscribe",
    summary: "Unsubscribe from an optional email message",
    tag: "email",
    pathParams: [],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  updateApp: {
    operationId: "updateApp",
    method: "PATCH",
    path: "/v1/apps/{app_id}",
    summary: "Rename an app using conditional version matching",
    tag: "apps",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  updateAppLimit: {
    operationId: "updateAppLimit",
    method: "PUT",
    path: "/v1/apps/{app_id}/limits",
    summary: "Lower an app or user limit within the tenant bound",
    tag: "limits",
    pathParams: ["app_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  updateContactPreferences: {
    operationId: "updateContactPreferences",
    method: "PUT",
    path: "/v1/contacts/{contact_id}/preferences",
    summary: "Update tenant contact message preferences",
    tag: "email",
    pathParams: ["contact_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  updateRegisteredOAuthClient: {
    operationId: "updateRegisteredOAuthClient",
    method: "PUT",
    path: "/oauth/register/{client_id}",
    summary: "Update a dynamically registered OAuth client (RFC 7592)",
    tag: "oauth",
    pathParams: ["client_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/json",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  uploadAudio: {
    operationId: "uploadAudio",
    method: "POST",
    path: "/v1/audio",
    summary: "Upload complete audio",
    tag: "audio",
    pathParams: [],
    queryParams: ["destination"],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/octet-stream",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  uploadRecordingChunk: {
    operationId: "uploadRecordingChunk",
    method: "POST",
    path: "/v1/recordings/{recording_id}/chunks",
    summary: "Upload a framed audio chunk",
    tag: "recordings",
    pathParams: ["recording_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: true,
    requestContentType: "application/octet-stream",
    responseContentType: "application/json",
    successStatus: 200,
    websocket: false,
  },
  uploadTurnAudio: {
    operationId: "uploadTurnAudio",
    method: "POST",
    path: "/v1/conversations/{conversation_id}/turns/{turn_id}/audio",
    summary: "Synthesize spoken audio for a turn",
    tag: "conversations",
    pathParams: ["conversation_id", "turn_id"],
    queryParams: [],
    headerParams: ["Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "audio/wav",
    successStatus: 202,
    websocket: false,
  },
  verifyWebhookEndpoint: {
    operationId: "verifyWebhookEndpoint",
    method: "POST",
    path: "/v1/webhook-endpoints/{endpoint_id}/verify",
    summary: "Send an endpoint verification challenge",
    tag: "webhooks",
    pathParams: ["endpoint_id"],
    queryParams: [],
    headerParams: ["Idempotency-Key", "Sap-User-Reference"],
    hasRequestBody: false,
    requestContentType: null,
    responseContentType: "application/json",
    successStatus: 202,
    websocket: false,
  },
} as const satisfies Record<PublicOperationId, OperationMetadata>;

export type GeneratedFetch = (input: string, init?: RequestInit) => Promise<Response>;

export interface GeneratedClientOptions {
  baseUrl: string;
  /** Caller-owned fetch implementation; defaults to globalThis.fetch. */
  fetch?: GeneratedFetch;
  /** Caller-owned headers sent on every request. */
  headers?: HeadersInit;
}

export interface GeneratedClient {
  addSpeakerSample(...args: OperationArgs<"addSpeakerSample">): Promise<OperationResponse<"addSpeakerSample">>;
  approveClientMetadataDocument(...args: OperationArgs<"approveClientMetadataDocument">): Promise<OperationResponse<"approveClientMetadataDocument">>;
  attachConversationStream(...args: OperationArgs<"attachConversationStream">): Promise<OperationResponse<"attachConversationStream">>;
  attachSessionStream(...args: OperationArgs<"attachSessionStream">): Promise<OperationResponse<"attachSessionStream">>;
  cancelTts(...args: OperationArgs<"cancelTts">): Promise<OperationResponse<"cancelTts">>;
  clusterMetrics(...args: OperationArgs<"clusterMetrics">): Promise<OperationResponse<"clusterMetrics">>;
  confirmEmailVerification(...args: OperationArgs<"confirmEmailVerification">): Promise<OperationResponse<"confirmEmailVerification">>;
  createApp(...args: OperationArgs<"createApp">): Promise<OperationResponse<"createApp">>;
  createAppKey(...args: OperationArgs<"createAppKey">): Promise<OperationResponse<"createAppKey">>;
  createAppOAuthClient(...args: OperationArgs<"createAppOAuthClient">): Promise<OperationResponse<"createAppOAuthClient">>;
  createConversation(...args: OperationArgs<"createConversation">): Promise<OperationResponse<"createConversation">>;
  createConversationGrant(...args: OperationArgs<"createConversationGrant">): Promise<OperationResponse<"createConversationGrant">>;
  createEmailContact(...args: OperationArgs<"createEmailContact">): Promise<OperationResponse<"createEmailContact">>;
  createJob(...args: OperationArgs<"createJob">): Promise<OperationResponse<"createJob">>;
  createLiveTicket(...args: OperationArgs<"createLiveTicket">): Promise<OperationResponse<"createLiveTicket">>;
  createRecording(...args: OperationArgs<"createRecording">): Promise<OperationResponse<"createRecording">>;
  createRecordingGrant(...args: OperationArgs<"createRecordingGrant">): Promise<OperationResponse<"createRecordingGrant">>;
  createRegistrationToken(...args: OperationArgs<"createRegistrationToken">): Promise<OperationResponse<"createRegistrationToken">>;
  createSession(...args: OperationArgs<"createSession">): Promise<OperationResponse<"createSession">>;
  createSpeaker(...args: OperationArgs<"createSpeaker">): Promise<OperationResponse<"createSpeaker">>;
  createSpeakerGrant(...args: OperationArgs<"createSpeakerGrant">): Promise<OperationResponse<"createSpeakerGrant">>;
  createTtsGrant(...args: OperationArgs<"createTtsGrant">): Promise<OperationResponse<"createTtsGrant">>;
  createTtsResource(...args: OperationArgs<"createTtsResource">): Promise<OperationResponse<"createTtsResource">>;
  createTurn(...args: OperationArgs<"createTurn">): Promise<OperationResponse<"createTurn">>;
  createWebhookEndpoint(...args: OperationArgs<"createWebhookEndpoint">): Promise<OperationResponse<"createWebhookEndpoint">>;
  deleteApp(...args: OperationArgs<"deleteApp">): Promise<OperationResponse<"deleteApp">>;
  deleteEmailContact(...args: OperationArgs<"deleteEmailContact">): Promise<OperationResponse<"deleteEmailContact">>;
  deleteRecording(...args: OperationArgs<"deleteRecording">): Promise<OperationResponse<"deleteRecording">>;
  deleteRegisteredOAuthClient(...args: OperationArgs<"deleteRegisteredOAuthClient">): Promise<OperationResponse<"deleteRegisteredOAuthClient">>;
  deleteSpeaker(...args: OperationArgs<"deleteSpeaker">): Promise<OperationResponse<"deleteSpeaker">>;
  deleteSpeakerSample(...args: OperationArgs<"deleteSpeakerSample">): Promise<OperationResponse<"deleteSpeakerSample">>;
  deleteWebhookEndpoint(...args: OperationArgs<"deleteWebhookEndpoint">): Promise<OperationResponse<"deleteWebhookEndpoint">>;
  finalizeRecording(...args: OperationArgs<"finalizeRecording">): Promise<OperationResponse<"finalizeRecording">>;
  getApp(...args: OperationArgs<"getApp">): Promise<OperationResponse<"getApp">>;
  getAppDeletionImpact(...args: OperationArgs<"getAppDeletionImpact">): Promise<OperationResponse<"getAppDeletionImpact">>;
  getAppKey(...args: OperationArgs<"getAppKey">): Promise<OperationResponse<"getAppKey">>;
  getAppOAuthClient(...args: OperationArgs<"getAppOAuthClient">): Promise<OperationResponse<"getAppOAuthClient">>;
  getBudgetAlerts(...args: OperationArgs<"getBudgetAlerts">): Promise<OperationResponse<"getBudgetAlerts">>;
  getContactPreferences(...args: OperationArgs<"getContactPreferences">): Promise<OperationResponse<"getContactPreferences">>;
  getConversation(...args: OperationArgs<"getConversation">): Promise<OperationResponse<"getConversation">>;
  getCosts(...args: OperationArgs<"getCosts">): Promise<OperationResponse<"getCosts">>;
  getJob(...args: OperationArgs<"getJob">): Promise<OperationResponse<"getJob">>;
  getLimits(...args: OperationArgs<"getLimits">): Promise<OperationResponse<"getLimits">>;
  getModelFile(...args: OperationArgs<"getModelFile">): Promise<OperationResponse<"getModelFile">>;
  getRecording(...args: OperationArgs<"getRecording">): Promise<OperationResponse<"getRecording">>;
  getRecordingAudio(...args: OperationArgs<"getRecordingAudio">): Promise<OperationResponse<"getRecordingAudio">>;
  getRecordingCost(...args: OperationArgs<"getRecordingCost">): Promise<OperationResponse<"getRecordingCost">>;
  getRecordingTranscript(...args: OperationArgs<"getRecordingTranscript">): Promise<OperationResponse<"getRecordingTranscript">>;
  getRegisteredOAuthClient(...args: OperationArgs<"getRegisteredOAuthClient">): Promise<OperationResponse<"getRegisteredOAuthClient">>;
  getRegistrationToken(...args: OperationArgs<"getRegistrationToken">): Promise<OperationResponse<"getRegistrationToken">>;
  getSession(...args: OperationArgs<"getSession">): Promise<OperationResponse<"getSession">>;
  getSessionTranscript(...args: OperationArgs<"getSessionTranscript">): Promise<OperationResponse<"getSessionTranscript">>;
  getSpeaker(...args: OperationArgs<"getSpeaker">): Promise<OperationResponse<"getSpeaker">>;
  getSpendLimit(...args: OperationArgs<"getSpendLimit">): Promise<OperationResponse<"getSpendLimit">>;
  getUsage(...args: OperationArgs<"getUsage">): Promise<OperationResponse<"getUsage">>;
  health(...args: OperationArgs<"health">): Promise<OperationResponse<"health">>;
  listAppDestinations(...args: OperationArgs<"listAppDestinations">): Promise<OperationResponse<"listAppDestinations">>;
  listAppKeys(...args: OperationArgs<"listAppKeys">): Promise<OperationResponse<"listAppKeys">>;
  listAppOAuthClients(...args: OperationArgs<"listAppOAuthClients">): Promise<OperationResponse<"listAppOAuthClients">>;
  listApps(...args: OperationArgs<"listApps">): Promise<OperationResponse<"listApps">>;
  listAppSpeakerSources(...args: OperationArgs<"listAppSpeakerSources">): Promise<OperationResponse<"listAppSpeakerSources">>;
  listAuditRecords(...args: OperationArgs<"listAuditRecords">): Promise<OperationResponse<"listAuditRecords">>;
  listBudgetAlertHistory(...args: OperationArgs<"listBudgetAlertHistory">): Promise<OperationResponse<"listBudgetAlertHistory">>;
  listEmailContacts(...args: OperationArgs<"listEmailContacts">): Promise<OperationResponse<"listEmailContacts">>;
  listManagementHistory(...args: OperationArgs<"listManagementHistory">): Promise<OperationResponse<"listManagementHistory">>;
  listModels(...args: OperationArgs<"listModels">): Promise<OperationResponse<"listModels">>;
  listRecordingEvents(...args: OperationArgs<"listRecordingEvents">): Promise<OperationResponse<"listRecordingEvents">>;
  listRecordings(...args: OperationArgs<"listRecordings">): Promise<OperationResponse<"listRecordings">>;
  listRegistrationTokens(...args: OperationArgs<"listRegistrationTokens">): Promise<OperationResponse<"listRegistrationTokens">>;
  listTranscriptRevisions(...args: OperationArgs<"listTranscriptRevisions">): Promise<OperationResponse<"listTranscriptRevisions">>;
  listWebhookDeliveries(...args: OperationArgs<"listWebhookDeliveries">): Promise<OperationResponse<"listWebhookDeliveries">>;
  listWebhookEndpoints(...args: OperationArgs<"listWebhookEndpoints">): Promise<OperationResponse<"listWebhookEndpoints">>;
  metrics(...args: OperationArgs<"metrics">): Promise<OperationResponse<"metrics">>;
  oauthAuthorizationServerMetadata(...args: OperationArgs<"oauthAuthorizationServerMetadata">): Promise<OperationResponse<"oauthAuthorizationServerMetadata">>;
  oauthAuthorize(...args: OperationArgs<"oauthAuthorize">): Promise<OperationResponse<"oauthAuthorize">>;
  oauthToken(...args: OperationArgs<"oauthToken">): Promise<OperationResponse<"oauthToken">>;
  openapiPublic(...args: OperationArgs<"openapiPublic">): Promise<OperationResponse<"openapiPublic">>;
  ready(...args: OperationArgs<"ready">): Promise<OperationResponse<"ready">>;
  redeliverWebhook(...args: OperationArgs<"redeliverWebhook">): Promise<OperationResponse<"redeliverWebhook">>;
  registerOAuthClient(...args: OperationArgs<"registerOAuthClient">): Promise<OperationResponse<"registerOAuthClient">>;
  removeSpendLimit(...args: OperationArgs<"removeSpendLimit">): Promise<OperationResponse<"removeSpendLimit">>;
  resendContactVerification(...args: OperationArgs<"resendContactVerification">): Promise<OperationResponse<"resendContactVerification">>;
  retranscribeRecording(...args: OperationArgs<"retranscribeRecording">): Promise<OperationResponse<"retranscribeRecording">>;
  revokeAppKey(...args: OperationArgs<"revokeAppKey">): Promise<OperationResponse<"revokeAppKey">>;
  revokeAppOAuthClient(...args: OperationArgs<"revokeAppOAuthClient">): Promise<OperationResponse<"revokeAppOAuthClient">>;
  revokeGrant(...args: OperationArgs<"revokeGrant">): Promise<OperationResponse<"revokeGrant">>;
  revokeRegistrationToken(...args: OperationArgs<"revokeRegistrationToken">): Promise<OperationResponse<"revokeRegistrationToken">>;
  rotateAppKey(...args: OperationArgs<"rotateAppKey">): Promise<OperationResponse<"rotateAppKey">>;
  rotateAppOAuthClient(...args: OperationArgs<"rotateAppOAuthClient">): Promise<OperationResponse<"rotateAppOAuthClient">>;
  rotateWebhookSecret(...args: OperationArgs<"rotateWebhookSecret">): Promise<OperationResponse<"rotateWebhookSecret">>;
  sendPanelEmailMessage(...args: OperationArgs<"sendPanelEmailMessage">): Promise<OperationResponse<"sendPanelEmailMessage">>;
  setBudgetAlerts(...args: OperationArgs<"setBudgetAlerts">): Promise<OperationResponse<"setBudgetAlerts">>;
  setSpendLimit(...args: OperationArgs<"setSpendLimit">): Promise<OperationResponse<"setSpendLimit">>;
  stopConversation(...args: OperationArgs<"stopConversation">): Promise<OperationResponse<"stopConversation">>;
  streamExistingTts(...args: OperationArgs<"streamExistingTts">): Promise<OperationResponse<"streamExistingTts">>;
  streamRecordingEvents(...args: OperationArgs<"streamRecordingEvents">): Promise<OperationResponse<"streamRecordingEvents">>;
  streamRecordingInput(...args: OperationArgs<"streamRecordingInput">): Promise<OperationResponse<"streamRecordingInput">>;
  streamTts(...args: OperationArgs<"streamTts">): Promise<OperationResponse<"streamTts">>;
  unsubscribeEmail(...args: OperationArgs<"unsubscribeEmail">): Promise<OperationResponse<"unsubscribeEmail">>;
  updateApp(...args: OperationArgs<"updateApp">): Promise<OperationResponse<"updateApp">>;
  updateAppLimit(...args: OperationArgs<"updateAppLimit">): Promise<OperationResponse<"updateAppLimit">>;
  updateContactPreferences(...args: OperationArgs<"updateContactPreferences">): Promise<OperationResponse<"updateContactPreferences">>;
  updateRegisteredOAuthClient(...args: OperationArgs<"updateRegisteredOAuthClient">): Promise<OperationResponse<"updateRegisteredOAuthClient">>;
  uploadAudio(...args: OperationArgs<"uploadAudio">): Promise<OperationResponse<"uploadAudio">>;
  uploadRecordingChunk(...args: OperationArgs<"uploadRecordingChunk">): Promise<OperationResponse<"uploadRecordingChunk">>;
  uploadTurnAudio(...args: OperationArgs<"uploadTurnAudio">): Promise<OperationResponse<"uploadTurnAudio">>;
  verifyWebhookEndpoint(...args: OperationArgs<"verifyWebhookEndpoint">): Promise<OperationResponse<"verifyWebhookEndpoint">>;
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

async function executeOperation<K extends PublicOperationId>(
  options: GeneratedClientOptions,
  operationId: K,
  request?: OperationRequest<K>,
): Promise<OperationResponse<K>> {
  const metadata = operations[operationId];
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
    addSpeakerSample: (...args) => executeOperation(options, "addSpeakerSample", ...args),
    approveClientMetadataDocument: (...args) => executeOperation(options, "approveClientMetadataDocument", ...args),
    attachConversationStream: (...args) => executeOperation(options, "attachConversationStream", ...args),
    attachSessionStream: (...args) => executeOperation(options, "attachSessionStream", ...args),
    cancelTts: (...args) => executeOperation(options, "cancelTts", ...args),
    clusterMetrics: (...args) => executeOperation(options, "clusterMetrics", ...args),
    confirmEmailVerification: (...args) => executeOperation(options, "confirmEmailVerification", ...args),
    createApp: (...args) => executeOperation(options, "createApp", ...args),
    createAppKey: (...args) => executeOperation(options, "createAppKey", ...args),
    createAppOAuthClient: (...args) => executeOperation(options, "createAppOAuthClient", ...args),
    createConversation: (...args) => executeOperation(options, "createConversation", ...args),
    createConversationGrant: (...args) => executeOperation(options, "createConversationGrant", ...args),
    createEmailContact: (...args) => executeOperation(options, "createEmailContact", ...args),
    createJob: (...args) => executeOperation(options, "createJob", ...args),
    createLiveTicket: (...args) => executeOperation(options, "createLiveTicket", ...args),
    createRecording: (...args) => executeOperation(options, "createRecording", ...args),
    createRecordingGrant: (...args) => executeOperation(options, "createRecordingGrant", ...args),
    createRegistrationToken: (...args) => executeOperation(options, "createRegistrationToken", ...args),
    createSession: (...args) => executeOperation(options, "createSession", ...args),
    createSpeaker: (...args) => executeOperation(options, "createSpeaker", ...args),
    createSpeakerGrant: (...args) => executeOperation(options, "createSpeakerGrant", ...args),
    createTtsGrant: (...args) => executeOperation(options, "createTtsGrant", ...args),
    createTtsResource: (...args) => executeOperation(options, "createTtsResource", ...args),
    createTurn: (...args) => executeOperation(options, "createTurn", ...args),
    createWebhookEndpoint: (...args) => executeOperation(options, "createWebhookEndpoint", ...args),
    deleteApp: (...args) => executeOperation(options, "deleteApp", ...args),
    deleteEmailContact: (...args) => executeOperation(options, "deleteEmailContact", ...args),
    deleteRecording: (...args) => executeOperation(options, "deleteRecording", ...args),
    deleteRegisteredOAuthClient: (...args) => executeOperation(options, "deleteRegisteredOAuthClient", ...args),
    deleteSpeaker: (...args) => executeOperation(options, "deleteSpeaker", ...args),
    deleteSpeakerSample: (...args) => executeOperation(options, "deleteSpeakerSample", ...args),
    deleteWebhookEndpoint: (...args) => executeOperation(options, "deleteWebhookEndpoint", ...args),
    finalizeRecording: (...args) => executeOperation(options, "finalizeRecording", ...args),
    getApp: (...args) => executeOperation(options, "getApp", ...args),
    getAppDeletionImpact: (...args) => executeOperation(options, "getAppDeletionImpact", ...args),
    getAppKey: (...args) => executeOperation(options, "getAppKey", ...args),
    getAppOAuthClient: (...args) => executeOperation(options, "getAppOAuthClient", ...args),
    getBudgetAlerts: (...args) => executeOperation(options, "getBudgetAlerts", ...args),
    getContactPreferences: (...args) => executeOperation(options, "getContactPreferences", ...args),
    getConversation: (...args) => executeOperation(options, "getConversation", ...args),
    getCosts: (...args) => executeOperation(options, "getCosts", ...args),
    getJob: (...args) => executeOperation(options, "getJob", ...args),
    getLimits: (...args) => executeOperation(options, "getLimits", ...args),
    getModelFile: (...args) => executeOperation(options, "getModelFile", ...args),
    getRecording: (...args) => executeOperation(options, "getRecording", ...args),
    getRecordingAudio: (...args) => executeOperation(options, "getRecordingAudio", ...args),
    getRecordingCost: (...args) => executeOperation(options, "getRecordingCost", ...args),
    getRecordingTranscript: (...args) => executeOperation(options, "getRecordingTranscript", ...args),
    getRegisteredOAuthClient: (...args) => executeOperation(options, "getRegisteredOAuthClient", ...args),
    getRegistrationToken: (...args) => executeOperation(options, "getRegistrationToken", ...args),
    getSession: (...args) => executeOperation(options, "getSession", ...args),
    getSessionTranscript: (...args) => executeOperation(options, "getSessionTranscript", ...args),
    getSpeaker: (...args) => executeOperation(options, "getSpeaker", ...args),
    getSpendLimit: (...args) => executeOperation(options, "getSpendLimit", ...args),
    getUsage: (...args) => executeOperation(options, "getUsage", ...args),
    health: (...args) => executeOperation(options, "health", ...args),
    listAppDestinations: (...args) => executeOperation(options, "listAppDestinations", ...args),
    listAppKeys: (...args) => executeOperation(options, "listAppKeys", ...args),
    listAppOAuthClients: (...args) => executeOperation(options, "listAppOAuthClients", ...args),
    listApps: (...args) => executeOperation(options, "listApps", ...args),
    listAppSpeakerSources: (...args) => executeOperation(options, "listAppSpeakerSources", ...args),
    listAuditRecords: (...args) => executeOperation(options, "listAuditRecords", ...args),
    listBudgetAlertHistory: (...args) => executeOperation(options, "listBudgetAlertHistory", ...args),
    listEmailContacts: (...args) => executeOperation(options, "listEmailContacts", ...args),
    listManagementHistory: (...args) => executeOperation(options, "listManagementHistory", ...args),
    listModels: (...args) => executeOperation(options, "listModels", ...args),
    listRecordingEvents: (...args) => executeOperation(options, "listRecordingEvents", ...args),
    listRecordings: (...args) => executeOperation(options, "listRecordings", ...args),
    listRegistrationTokens: (...args) => executeOperation(options, "listRegistrationTokens", ...args),
    listTranscriptRevisions: (...args) => executeOperation(options, "listTranscriptRevisions", ...args),
    listWebhookDeliveries: (...args) => executeOperation(options, "listWebhookDeliveries", ...args),
    listWebhookEndpoints: (...args) => executeOperation(options, "listWebhookEndpoints", ...args),
    metrics: (...args) => executeOperation(options, "metrics", ...args),
    oauthAuthorizationServerMetadata: (...args) => executeOperation(options, "oauthAuthorizationServerMetadata", ...args),
    oauthAuthorize: (...args) => executeOperation(options, "oauthAuthorize", ...args),
    oauthToken: (...args) => executeOperation(options, "oauthToken", ...args),
    openapiPublic: (...args) => executeOperation(options, "openapiPublic", ...args),
    ready: (...args) => executeOperation(options, "ready", ...args),
    redeliverWebhook: (...args) => executeOperation(options, "redeliverWebhook", ...args),
    registerOAuthClient: (...args) => executeOperation(options, "registerOAuthClient", ...args),
    removeSpendLimit: (...args) => executeOperation(options, "removeSpendLimit", ...args),
    resendContactVerification: (...args) => executeOperation(options, "resendContactVerification", ...args),
    retranscribeRecording: (...args) => executeOperation(options, "retranscribeRecording", ...args),
    revokeAppKey: (...args) => executeOperation(options, "revokeAppKey", ...args),
    revokeAppOAuthClient: (...args) => executeOperation(options, "revokeAppOAuthClient", ...args),
    revokeGrant: (...args) => executeOperation(options, "revokeGrant", ...args),
    revokeRegistrationToken: (...args) => executeOperation(options, "revokeRegistrationToken", ...args),
    rotateAppKey: (...args) => executeOperation(options, "rotateAppKey", ...args),
    rotateAppOAuthClient: (...args) => executeOperation(options, "rotateAppOAuthClient", ...args),
    rotateWebhookSecret: (...args) => executeOperation(options, "rotateWebhookSecret", ...args),
    sendPanelEmailMessage: (...args) => executeOperation(options, "sendPanelEmailMessage", ...args),
    setBudgetAlerts: (...args) => executeOperation(options, "setBudgetAlerts", ...args),
    setSpendLimit: (...args) => executeOperation(options, "setSpendLimit", ...args),
    stopConversation: (...args) => executeOperation(options, "stopConversation", ...args),
    streamExistingTts: (...args) => executeOperation(options, "streamExistingTts", ...args),
    streamRecordingEvents: (...args) => executeOperation(options, "streamRecordingEvents", ...args),
    streamRecordingInput: (...args) => executeOperation(options, "streamRecordingInput", ...args),
    streamTts: (...args) => executeOperation(options, "streamTts", ...args),
    unsubscribeEmail: (...args) => executeOperation(options, "unsubscribeEmail", ...args),
    updateApp: (...args) => executeOperation(options, "updateApp", ...args),
    updateAppLimit: (...args) => executeOperation(options, "updateAppLimit", ...args),
    updateContactPreferences: (...args) => executeOperation(options, "updateContactPreferences", ...args),
    updateRegisteredOAuthClient: (...args) => executeOperation(options, "updateRegisteredOAuthClient", ...args),
    uploadAudio: (...args) => executeOperation(options, "uploadAudio", ...args),
    uploadRecordingChunk: (...args) => executeOperation(options, "uploadRecordingChunk", ...args),
    uploadTurnAudio: (...args) => executeOperation(options, "uploadTurnAudio", ...args),
    verifyWebhookEndpoint: (...args) => executeOperation(options, "verifyWebhookEndpoint", ...args),
  };
}
