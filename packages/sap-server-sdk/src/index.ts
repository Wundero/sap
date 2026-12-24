import { z } from "zod";

import {
  Transport,
  type CredentialProvider,
  type FetchLike,
  type RequestOptions,
  type RetryOptions,
} from "./transport";
import type {
  AddedSpeakerSample,
  BinaryBody,
  ChunkAck,
  Conversation,
  CreateConversationInput,
  CreateJobInput,
  CreateLiveTicketInput,
  CreateRecordingGrantInput,
  CreateRecordingInput,
  CreateSessionInput,
  CreateSpeakerInput,
  CreateTtsResourceInput,
  CreatedConversation,
  CreatedJob,
  CreatedLiveTicket,
  CreatedRecording,
  CreatedRecordingGrant,
  CreatedSession,
  CreatedSpeaker,
  CreatedTtsResource,
  CreatedTurn,
  CreatedWebhookEndpoint,
  Job,
  JobIds,
  ModelManifest,
  Recording,
  RecordingAudioOptions,
  RecordingEvents,
  RecordingPage,
  RecordingTranscript,
  RevokedGrant,
  RotateWebhookSecretResult,
  Session,
  SessionTranscript,
  Speaker,
  TranscriptRevisions,
  TtsStreamInput,
  UploadedAudio,
  VerifiedWebhookEndpoint,
  WebhookDelivery,
  WebhookEndpoint,
  WebhookEventType,
} from "./types";
import { WEBHOOK_EVENT_TYPES } from "./types";

export {
  SapApiError,
  SapConnectionError,
  type CredentialProvider,
  type RequestOptions,
  type RetryOptions,
  type SapApiErrorCode,
} from "./transport";
export type * from "./types";

export interface SapClientOptions {
  baseUrl: string;
  credential: string | CredentialProvider;
  fetch?: FetchLike;
  retry?: RetryOptions;
  timeoutMs?: number;
}

const policySchema = z.record(z.string(), z.unknown());

const createJobInput = z
  .object({
    audio_id: z.string().min(1),
    policy: policySchema.optional(),
    queue: z.string().min(1).optional(),
    priority: z.number().int().optional(),
  })
  .strict();

const createGrantInput = z
  .object({
    user_ref: z.string().min(1).max(512),
    role: z.enum(["member", "viewer"]).optional(),
    scopes: z.array(z.string()).optional(),
    ttl_seconds: z.number().int().optional(),
  })
  .strict();

const createRecordingInput = z
  .object({
    source: z.enum(["live", "upload"]),
    title: z.string().nullable().optional(),
    destination: z.string().optional(),
    media_type: z.string().optional(),
    policy: policySchema.optional(),
    draft_mode: z.enum(["server", "client"]).optional(),
    expected_size_bytes: z.number().int().nonnegative().nullable().optional(),
    checksum_sha256: z
      .string()
      .regex(/^[0-9a-fA-F]{64}$/)
      .nullable()
      .optional(),
    grant: createGrantInput.nullable().optional(),
  })
  .strict();

const retranscribeInput = z
  .object({
    policy: policySchema.optional(),
  })
  .strict();

const finalizeRecordingInput = z
  .object({
    checksum_sha256: z
      .string()
      .regex(/^[0-9a-fA-F]{64}$/)
      .optional(),
  })
  .strict();

const createLiveTicketInput = z.union([
  z
    .object({
      resource_kind: z.literal("recording"),
      resource_id: z.string().min(1),
      operation: z.enum(["stream", "events"]),
    })
    .strict(),
  z
    .object({
      resource_kind: z.literal("conversation"),
      resource_id: z.string().min(1),
      operation: z.literal("stream"),
    })
    .strict(),
]);

const createTtsResourceInput = z
  .object({
    grant: createGrantInput.nullable().optional(),
  })
  .strict();

const ttsStreamInput = z
  .object({
    text: z.string().min(1).max(10_000),
    language: z.string().optional(),
    voice: z.string().optional(),
  })
  .strict();

const createSessionInput = z
  .object({
    destination: z.string().optional(),
    draft_mode: z.enum(["server", "client"]).optional(),
    media_type: z.string().optional(),
    policy: policySchema.optional(),
  })
  .strict();

const createSpeakerInput = z
  .object({
    external_id: z.string().min(1),
    display_name: z.string().nullable().optional(),
    grant: createGrantInput.nullable().optional(),
  })
  .strict();

const createConversationInput = z
  .object({
    destination: z.string().optional(),
    media_type: z.string().optional(),
    policy: policySchema.optional(),
    voice: z.string().optional(),
    language: z.string().optional(),
    wake_phrases: z.array(z.string()).optional(),
    end_of_thought_silence_ms: z.number().int().nonnegative().optional(),
    wake_phrase_tolerance: z.number().optional(),
    wake_backend: z.string().optional(),
    grant: createGrantInput.nullable().optional(),
  })
  .strict();

const createTurnInput = z
  .object({
    text: z
      .string()
      .min(1)
      .refine((value) => value.trim().length > 0, "text must not be blank"),
  })
  .strict();

const createEndpointInput = z
  .object({
    url: z.string().url(),
    event_types: z.array(z.enum(WEBHOOK_EVENT_TYPES)).min(1),
  })
  .strict();

function queryString(
  query: Record<string, string | number | undefined> = {},
): string {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value !== undefined) params.set(key, String(value));
  }
  return params.size ? `?${params}` : "";
}

function withHeaders(
  request: RequestOptions,
  additions: Record<string, string>,
): RequestOptions {
  if (Object.keys(additions).length === 0) return request;
  const headers = new Headers(request.headers);
  for (const [key, value] of Object.entries(additions)) headers.set(key, value);
  return { ...request, headers };
}

export function createSapClient(options: SapClientOptions) {
  const transport = new Transport(options);

  const jobs = {
    async create(input: CreateJobInput, request: RequestOptions = {}): Promise<CreatedJob> {
      const body = createJobInput.parse(input);
      return transport.request({ method: "POST", path: "/v1/jobs", body, idempotent: true, options: request });
    },
    get(id: string, request: RequestOptions = {}): Promise<Job> {
      return transport.request({ method: "GET", path: `/v1/jobs/${encodeURIComponent(id)}`, options: request });
    },
  };

  const audio = {
    upload(
      body: BinaryBody,
      uploadOptions: { destination?: string; contentType?: string } = {},
      request: RequestOptions = {},
    ): Promise<UploadedAudio> {
      const query = queryString({ destination: uploadOptions.destination });
      return transport.request({
        method: "POST",
        path: `/v1/audio${query}`,
        rawBody: body as BodyInit,
        contentType: uploadOptions.contentType ?? "application/octet-stream",
        options: request,
      });
    },
  };

  const models = {
    list(request: RequestOptions = {}): Promise<ModelManifest> {
      return transport.request({ method: "GET", path: "/v1/models", options: request });
    },
    file(
      modelId: string,
      fileName: string,
      fileOptions: { range?: string; ifNoneMatch?: string } = {},
      request: RequestOptions = {},
    ): Promise<Response> {
      const headers: Record<string, string> = {};
      if (fileOptions.range) headers.range = fileOptions.range;
      if (fileOptions.ifNoneMatch) headers["if-none-match"] = fileOptions.ifNoneMatch;
      return transport.requestRaw({
        method: "GET",
        path: `/v1/models/${encodeURIComponent(modelId)}/files/${encodeURIComponent(fileName)}`,
        options: withHeaders(request, headers),
      });
    },
  };

  const recordings = {
    async create(
      input: CreateRecordingInput,
      request: RequestOptions = {},
    ): Promise<CreatedRecording> {
      const body = createRecordingInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/recordings",
        body,
        idempotent: true,
        options: request,
      });
    },
    list(
      listOptions: { limit?: number; cursor?: string } = {},
      request: RequestOptions = {},
    ): Promise<RecordingPage> {
      const query = queryString({
        limit: listOptions.limit,
        cursor: listOptions.cursor,
      });
      return transport.request({
        method: "GET",
        path: `/v1/recordings${query}`,
        options: request,
      });
    },
    get(id: string, request: RequestOptions = {}): Promise<Recording> {
      return transport.request({
        method: "GET",
        path: `/v1/recordings/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    delete(id: string, request: RequestOptions = {}): Promise<void> {
      return transport.request({
        method: "DELETE",
        path: `/v1/recordings/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    transcript(id: string, request: RequestOptions = {}): Promise<RecordingTranscript> {
      return transport.request({
        method: "GET",
        path: `/v1/recordings/${encodeURIComponent(id)}/transcript`,
        options: request,
      });
    },
    revisions(
      id: string,
      revisionOptions: { streamId?: number; channelIndex?: number } = {},
      request: RequestOptions = {},
    ): Promise<TranscriptRevisions> {
      const query = queryString({
        stream_id: revisionOptions.streamId,
        channel_index: revisionOptions.channelIndex,
      });
      return transport.request({
        method: "GET",
        path: `/v1/recordings/${encodeURIComponent(id)}/transcript/revisions${query}`,
        options: request,
      });
    },
    audio(
      id: string,
      audioOptions: RecordingAudioOptions = {},
      request: RequestOptions = {},
    ): Promise<Response> {
      const query = queryString({
        stream_id: audioOptions.streamId,
        channel_index: audioOptions.channelIndex,
      });
      const additions: Record<string, string> = {};
      if (audioOptions.range) additions.range = audioOptions.range;
      return transport.requestRaw({
        method: "GET",
        path: `/v1/recordings/${encodeURIComponent(id)}/audio${query}`,
        options: withHeaders(request, additions),
      });
    },
    events(
      id: string,
      eventOptions: { after?: number; limit?: number } = {},
      request: RequestOptions = {},
    ): Promise<RecordingEvents> {
      const query = queryString({
        after: eventOptions.after,
        limit: eventOptions.limit,
      });
      return transport.request({
        method: "GET",
        path: `/v1/recordings/${encodeURIComponent(id)}/events${query}`,
        options: request,
      });
    },
    async retranscribe(
      id: string,
      input: { policy?: Record<string, unknown> } = {},
      request: RequestOptions = {},
    ): Promise<JobIds> {
      const body = retranscribeInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/recordings/${encodeURIComponent(id)}/transcriptions`,
        body,
        idempotent: true,
        options: request,
      });
    },
    async finalize(
      id: string,
      input: { checksum_sha256?: string } = {},
      request: RequestOptions = {},
    ): Promise<JobIds> {
      const body = finalizeRecordingInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/recordings/${encodeURIComponent(id)}/finalize`,
        body,
        options: request,
      });
    },
    uploadChunk(
      id: string,
      chunk: BinaryBody,
      request: RequestOptions = {},
    ): Promise<ChunkAck> {
      return transport.request({
        method: "POST",
        path: `/v1/recordings/${encodeURIComponent(id)}/chunks`,
        rawBody: chunk as BodyInit,
        contentType: "application/octet-stream",
        options: request,
      });
    },
  };

  const grants = {
    async createRecordingGrant(
      recordingId: string,
      input: CreateRecordingGrantInput,
      request: RequestOptions = {},
    ): Promise<CreatedRecordingGrant> {
      const body = createGrantInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/recordings/${encodeURIComponent(recordingId)}/grants`,
        body,
        idempotent: true,
        options: request,
      });
    },
    revokeGrant(grantId: string, request: RequestOptions = {}): Promise<RevokedGrant> {
      return transport.request({
        method: "DELETE",
        path: `/v1/grants/${encodeURIComponent(grantId)}`,
        options: request,
      });
    },
    async createLiveTicket(
      input: CreateLiveTicketInput,
      request: RequestOptions = {},
    ): Promise<CreatedLiveTicket> {
      const body = createLiveTicketInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/live-tickets",
        body,
        idempotent: true,
        options: request,
      });
    },
  };

  const tts = {
    async stream(input: TtsStreamInput, request: RequestOptions = {}): Promise<Response> {
      const body = ttsStreamInput.parse(input);
      return transport.requestRaw({
        method: "POST",
        path: "/v1/tts/stream",
        body,
        options: request,
      });
    },
    cancel(requestId: string, request: RequestOptions = {}): Promise<void> {
      return transport.request({
        method: "POST",
        path: `/v1/tts/stream/${encodeURIComponent(requestId)}/cancel`,
        options: request,
      });
    },
    async createRequest(
      input: CreateTtsResourceInput = {},
      request: RequestOptions = {},
    ): Promise<CreatedTtsResource> {
      const body = createTtsResourceInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/tts/requests",
        body,
        idempotent: true,
        options: request,
      });
    },
    async createGrant(
      requestId: string,
      input: CreateRecordingGrantInput,
      request: RequestOptions = {},
    ): Promise<CreatedRecordingGrant> {
      const body = createGrantInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/tts/requests/${encodeURIComponent(requestId)}/grants`,
        body,
        idempotent: true,
        options: request,
      });
    },
    async streamExisting(
      requestId: string,
      input: TtsStreamInput,
      request: RequestOptions = {},
    ): Promise<Response> {
      const body = ttsStreamInput.parse(input);
      return transport.requestRaw({
        method: "POST",
        path: `/v1/tts/requests/${encodeURIComponent(requestId)}/stream`,
        body,
        options: request,
      });
    },
  };

  const sessions = {
    async create(
      input: CreateSessionInput = {},
      request: RequestOptions = {},
    ): Promise<CreatedSession> {
      const body = createSessionInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/sessions",
        body,
        idempotent: true,
        options: request,
      });
    },
    get(id: string, request: RequestOptions = {}): Promise<Session> {
      return transport.request({
        method: "GET",
        path: `/v1/sessions/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    transcript(id: string, request: RequestOptions = {}): Promise<SessionTranscript> {
      return transport.request({
        method: "GET",
        path: `/v1/sessions/${encodeURIComponent(id)}/transcript`,
        options: request,
      });
    },
  };

  const speakers = {
    async create(
      input: CreateSpeakerInput,
      request: RequestOptions = {},
    ): Promise<CreatedSpeaker> {
      const body = createSpeakerInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/speakers",
        body,
        idempotent: true,
        options: request,
      });
    },
    get(id: string, request: RequestOptions = {}): Promise<Speaker> {
      return transport.request({
        method: "GET",
        path: `/v1/speakers/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    delete(id: string, request: RequestOptions = {}): Promise<void> {
      return transport.request({
        method: "DELETE",
        path: `/v1/speakers/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    addSample(
      speakerId: string,
      body: BinaryBody,
      sampleOptions: { destination?: string; contentType?: string } = {},
      request: RequestOptions = {},
    ): Promise<AddedSpeakerSample> {
      const query = queryString({ destination: sampleOptions.destination });
      return transport.request({
        method: "POST",
        path: `/v1/speakers/${encodeURIComponent(speakerId)}/samples${query}`,
        rawBody: body as BodyInit,
        contentType: sampleOptions.contentType ?? "audio/wav",
        options: request,
      });
    },
    deleteSample(
      speakerId: string,
      sampleId: string,
      request: RequestOptions = {},
    ): Promise<void> {
      return transport.request({
        method: "DELETE",
        path: `/v1/speakers/${encodeURIComponent(speakerId)}/samples/${encodeURIComponent(sampleId)}`,
        options: request,
      });
    },
    async createGrant(
      speakerId: string,
      input: CreateRecordingGrantInput,
      request: RequestOptions = {},
    ): Promise<CreatedRecordingGrant> {
      const body = createGrantInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/speakers/${encodeURIComponent(speakerId)}/grants`,
        body,
        idempotent: true,
        options: request,
      });
    },
  };

  const conversations = {
    async create(
      input: CreateConversationInput = {},
      request: RequestOptions = {},
    ): Promise<CreatedConversation> {
      const body = createConversationInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/conversations",
        body,
        idempotent: true,
        options: request,
      });
    },
    get(id: string, request: RequestOptions = {}): Promise<Conversation> {
      return transport.request({
        method: "GET",
        path: `/v1/conversations/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    stop(id: string, request: RequestOptions = {}): Promise<void> {
      return transport.request({
        method: "POST",
        path: `/v1/conversations/${encodeURIComponent(id)}/stop`,
        idempotent: true,
        options: request,
      });
    },
    async createTurn(
      id: string,
      text: string,
      request: RequestOptions = {},
    ): Promise<CreatedTurn> {
      const body = createTurnInput.parse({ text });
      return transport.request({
        method: "POST",
        path: `/v1/conversations/${encodeURIComponent(id)}/turns`,
        body,
        idempotent: true,
        options: request,
      });
    },
    turnAudio(
      conversationId: string,
      turnId: string,
      request: RequestOptions = {},
    ): Promise<Response> {
      return transport.requestRaw({
        method: "POST",
        path: `/v1/conversations/${encodeURIComponent(conversationId)}/turns/${encodeURIComponent(turnId)}/audio`,
        options: request,
      });
    },
    async createGrant(
      conversationId: string,
      input: CreateRecordingGrantInput,
      request: RequestOptions = {},
    ): Promise<CreatedRecordingGrant> {
      const body = createGrantInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/conversations/${encodeURIComponent(conversationId)}/grants`,
        body,
        idempotent: true,
        options: request,
      });
    },
  };

  const webhooks = {
    async create(
      input: { url: string; event_types: WebhookEventType[] },
      request: RequestOptions = {},
    ): Promise<CreatedWebhookEndpoint> {
      const body = createEndpointInput.parse(input) as {
        url: string;
        event_types: WebhookEventType[];
      };
      return transport.request({
        method: "POST",
        path: "/v1/webhook-endpoints",
        body,
        idempotent: true,
        options: request,
      });
    },
    list(request: RequestOptions = {}): Promise<WebhookEndpoint[]> {
      return transport.request({ method: "GET", path: "/v1/webhook-endpoints", options: request });
    },
    delete(id: string, request: RequestOptions = {}): Promise<void> {
      return transport.request({
        method: "DELETE",
        path: `/v1/webhook-endpoints/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    verify(
      id: string,
      request: RequestOptions = {},
    ): Promise<VerifiedWebhookEndpoint> {
      return transport.request({
        method: "POST",
        path: `/v1/webhook-endpoints/${encodeURIComponent(id)}/verify`,
        idempotent: true,
        options: request,
      });
    },
    rotateSecret(
      id: string,
      request: RequestOptions = {},
    ): Promise<RotateWebhookSecretResult> {
      return transport.request({
        method: "POST",
        path: `/v1/webhook-endpoints/${encodeURIComponent(id)}/rotate-secret`,
        idempotent: true,
        options: request,
      });
    },
    deliveries(endpointId?: string, request: RequestOptions = {}): Promise<WebhookDelivery[]> {
      const query = endpointId ? `?endpoint_id=${encodeURIComponent(endpointId)}` : "";
      return transport.request({ method: "GET", path: `/v1/webhook-deliveries${query}`, options: request });
    },
    redeliver(deliveryId: string, request: RequestOptions = {}): Promise<{ id: string }> {
      return transport.request({
        method: "POST",
        path: `/v1/webhook-deliveries/${encodeURIComponent(deliveryId)}/redeliver`,
        idempotent: true,
        options: request,
      });
    },
  };

  async function request<T>(
    method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE",
    path: string,
    requestOptions: RequestOptions & { body?: unknown; idempotent?: boolean } = {},
  ): Promise<T> {
    const { body, idempotent, ...rest } = requestOptions;
    return transport.request({
      method,
      path,
      body,
      idempotent,
      options: rest,
    });
  }

  async function requestRaw(
    method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE",
    path: string,
    requestOptions: RequestOptions & { body?: unknown } = {},
  ): Promise<Response> {
    const { body, ...rest } = requestOptions;
    return transport.requestRaw({
      method,
      path,
      body,
      options: rest,
    });
  }

  return {
    jobs,
    audio,
    models,
    recordings,
    grants,
    tts,
    sessions,
    speakers,
    conversations,
    webhooks,
    request,
    requestRaw,
  };
}
