import type { ZodType } from "zod";

import type {
  SapEvent,
  SapKnownEvent,
  SapKnownEventMap,
  SapUnknownEvent,
  WebhookEventType,
} from "./types";
import {
  JobCreatedEventDataSchema,
  JobEventDataSchema,
  SessionClosedEventDataSchema,
  SpendAlertTriggeredEventDataSchema,
  SpendAlertsUpdatedEventDataSchema,
  SpendLimitUpdatedEventDataSchema,
  SpendPeriodUpdatedEventDataSchema,
  TranscriptReadyEventDataSchema,
  WebhookEndpointVerificationDataSchema,
  WebhookEventEnvelopeSchema,
} from "./zod";

const envelope = WebhookEventEnvelopeSchema;

const knownData: { [K in WebhookEventType]: ZodType<SapKnownEventMap[K]> } = {
  "job.created": JobCreatedEventDataSchema,
  "job.started": JobEventDataSchema,
  "job.succeeded": JobEventDataSchema,
  "job.failed": JobEventDataSchema,
  "session.closed": SessionClosedEventDataSchema,
  "transcript.ready": TranscriptReadyEventDataSchema,
  "spend.limit.updated": SpendLimitUpdatedEventDataSchema,
  "spend.period.updated": SpendPeriodUpdatedEventDataSchema,
  "spend.alerts.updated": SpendAlertsUpdatedEventDataSchema,
  "spend.alert.triggered": SpendAlertTriggeredEventDataSchema,
};

export class WebhookError extends Error {
  constructor(
    readonly code: string,
    override readonly message: string,
    readonly status: number,
  ) {
    super(message);
    this.name = "WebhookError";
  }
}

export interface WebhookSecretOptions {
  secrets: string | string[];
  toleranceSeconds?: number;
}

type SecretOptions = WebhookSecretOptions;
type HeaderInput = Headers | Record<string, string | undefined>;

const encoder = new TextEncoder();

function header(headers: HeaderInput, name: string): string | null {
  if (headers instanceof Headers) return headers.get(name);
  for (const [key, value] of Object.entries(headers)) {
    if (key.toLowerCase() === name) return value ?? null;
  }
  return null;
}

function toBytes(hex: string): Uint8Array {
  if (hex.length === 0 || hex.length % 2 !== 0 || !/^[0-9a-f]+$/i.test(hex)) {
    throw new WebhookError("invalid_signature", "Malformed webhook signature", 401);
  }
  const bytes = new Uint8Array(hex.length / 2);
  for (let i = 0; i < bytes.length; i++) {
    bytes[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return bytes;
}

function parseSignature(value: string): { timestamp: number; signatures: string[] } {
  let timestamp: number | null = null;
  const signatures: string[] = [];
  for (const part of value.split(",")) {
    const [name, ...rest] = part.split("=");
    const content = rest.join("=");
    if (name === "t") {
      if (!/^\d+$/.test(content)) {
        throw new WebhookError("invalid_signature", "Malformed webhook timestamp", 401);
      }
      timestamp = Number(content);
    } else if (name === "v1") {
      signatures.push(content);
    }
  }
  if (timestamp === null || signatures.length === 0) {
    throw new WebhookError("invalid_signature", "Missing webhook signature", 401);
  }
  return { timestamp, signatures };
}

async function verifySignature(
  body: Uint8Array,
  signatureHeader: string | null,
  secretOptions: SecretOptions,
): Promise<void> {
  if (!signatureHeader) {
    throw new WebhookError("missing_signature", "Missing webhook signature", 401);
  }
  const { timestamp, signatures } = parseSignature(signatureHeader);
  const now = Math.floor(Date.now() / 1000);
  const tolerance = secretOptions.toleranceSeconds ?? 300;
  if (Math.abs(now - timestamp) > tolerance) {
    throw new WebhookError("stale_signature", "Webhook signature timestamp is outside tolerance", 401);
  }
  const signed = new Uint8Array(encoder.encode(`${timestamp}.`).length + body.length);
  const prefix = encoder.encode(`${timestamp}.`);
  signed.set(prefix);
  signed.set(body, prefix.length);
  const secrets = typeof secretOptions.secrets === "string" ? [secretOptions.secrets] : secretOptions.secrets;
  if (secrets.length === 0) {
    throw new WebhookError("misconfigured", "No webhook secrets configured", 500);
  }
  for (const secret of secrets) {
    const key = await crypto.subtle.importKey(
      "raw",
      encoder.encode(secret),
      { name: "HMAC", hash: "SHA-256" },
      false,
      ["verify"],
    );
    for (const signature of signatures) {
      const valid = await crypto.subtle.verify(
        "HMAC",
        key,
        toBytes(signature) as BufferSource,
        signed as BufferSource,
      );
      if (valid) return;
    }
  }
  throw new WebhookError("invalid_signature", "Webhook signature did not match", 401);
}

type Parsed =
  | { kind: "event"; event: SapEvent }
  | { kind: "verification"; challenge: string };

const MAX_BODY_BYTES = 1_048_576;

function declaredTooLarge(request: Request): boolean {
  const value = header(request.headers, "content-length");
  return value !== null && /^\d+$/.test(value) && Number(value) > MAX_BODY_BYTES;
}

async function readCappedBody(request: Request): Promise<Uint8Array> {
  if (declaredTooLarge(request)) {
    await request.body?.cancel().catch(() => {});
    throw new WebhookError("payload_too_large", "Webhook body exceeds 1 MiB", 413);
  }
  if (!request.body) return new Uint8Array();
  const reader = request.body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      if (!value) continue;
      total += value.byteLength;
      if (total > MAX_BODY_BYTES) {
        await reader.cancel("payload too large").catch(() => {});
        throw new WebhookError("payload_too_large", "Webhook body exceeds 1 MiB", 413);
      }
      chunks.push(value);
    }
  } finally {
    try {
      reader.releaseLock();
    } catch {
      // Lock release can fail after cancellation; the stream is already closed.
    }
  }
  const body = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    body.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return body;
}

async function readRequest(request: Request, options: SecretOptions): Promise<Parsed> {
  const body = await readCappedBody(request);
  await verifySignature(body, header(request.headers, "sap-signature"), options);
  let value: unknown;
  try {
    value = JSON.parse(new TextDecoder().decode(body));
  } catch {
    throw new WebhookError("invalid_json", "Webhook body is not valid JSON", 400);
  }
  const parsed = envelope.safeParse(value);
  if (!parsed.success) {
    throw new WebhookError("invalid_event", "Webhook body is not a valid event", 400);
  }
  if (parsed.data.type === "webhook.endpoint.verification") {
    const data = WebhookEndpointVerificationDataSchema.safeParse(parsed.data.data);
    if (!data.success) {
      throw new WebhookError("invalid_event", "Invalid endpoint verification request", 400);
    }
    return { kind: "verification", challenge: data.data.challenge };
  }
  if (Object.hasOwn(knownData, parsed.data.type)) {
    const knownType = parsed.data.type as WebhookEventType;
    const data = knownData[knownType].safeParse(parsed.data.data);
    if (!data.success) {
      throw new WebhookError("invalid_event", "Webhook event data did not match its type", 400);
    }
    return {
      kind: "event",
      event: {
        known: true,
        id: parsed.data.id,
        type: knownType,
        createdAt: parsed.data.createdAt,
        data: data.data,
      } as SapKnownEvent,
    };
  }
  return { kind: "event", event: { ...parsed.data, known: false } as SapUnknownEvent };
}

export async function verifyWebhookRequest(
  request: Request,
  options: WebhookSecretOptions,
): Promise<SapEvent> {
  const parsed = await readRequest(request, options);
  if (parsed.kind === "verification") {
    throw new WebhookError(
      "verification_request",
      "Endpoint verification must be handled by the webhook handler",
      400,
    );
  }
  return parsed.event;
}

export async function answerWebhookVerification(
  request: Request,
  options: WebhookSecretOptions,
): Promise<Response> {
  const parsed = await readRequest(request, options);
  if (parsed.kind !== "verification") {
    throw new WebhookError("not_verification", "Request is not an endpoint verification", 400);
  }
  return Response.json({ challenge: parsed.challenge });
}

export type SapEventHandler = (event: SapKnownEvent) => void | Promise<void>;
export type SapUnknownEventHandler = (event: SapUnknownEvent) => void | Promise<void>;

export function createSapWebhookHandler(options: WebhookSecretOptions & {
  handle: SapEventHandler;
  onUnknown?: SapUnknownEventHandler;
}): (request: Request) => Promise<Response> {
  return async (request) => {
    try {
      const parsed = await readRequest(request, options);
      if (parsed.kind === "verification") {
        return Response.json({ challenge: parsed.challenge });
      }
      if (!parsed.event.known) {
        await options.onUnknown?.(parsed.event);
        return new Response(null, { status: 204 });
      }
      await options.handle(parsed.event);
      return new Response(null, { status: 204 });
    } catch (error) {
      if (error instanceof WebhookError) {
        return Response.json({ error: error.code }, { status: error.status });
      }
      return Response.json({ error: "handler_failed" }, { status: 500 });
    }
  };
}
