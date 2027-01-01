import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

import type { components, operations as ApiOperations } from "../src/api-types";
import { WEBHOOK_EVENT_TYPES } from "../src/types";
import {
  createGeneratedClient,
  operations,
  type GeneratedClient,
  type OperationArgs,
  type OperationRequest,
  type OperationResponse,
  type PathParamsFor,
  type QueryParamsFor,
  type RequestBodyFor,
} from "../src/generated";
import * as generatedZod from "../src/zod";

type Equal<Left, Right> =
  (<Value>() => Value extends Left ? 1 : 2) extends <Value>() => Value extends Right ? 1 : 2
    ? true
    : false;
type Assert<Value extends true> = Value;

type _OperationIdsMatchApiTypes = Assert<Equal<keyof typeof operations, keyof ApiOperations>>;
type _ClientIdsMatchApiTypes = Assert<Equal<keyof GeneratedClient, keyof ApiOperations>>;
type _CreateJobBody = Assert<Equal<RequestBodyFor<"createJob">, components["schemas"]["CreateJob"]>>;
type _CreateAppBody = Assert<Equal<RequestBodyFor<"createApp">, components["schemas"]["CreateManagedApp"]>>;
type _UpdateAppBody = Assert<Equal<RequestBodyFor<"updateApp">, components["schemas"]["UpdateManagedApp"]>>;
type _DeleteAppBody = Assert<Equal<RequestBodyFor<"deleteApp">, components["schemas"]["DeleteManagedApp"]>>;
type _CreateAppKeyBody = Assert<Equal<RequestBodyFor<"createAppKey">, components["schemas"]["CreateAppKey"]>>;
type _CreateAppOAuthClientBody = Assert<
  Equal<RequestBodyFor<"createAppOAuthClient">, components["schemas"]["CreateManagedOAuthClient"]>
>;
type _CreateRegistrationTokenBody = Assert<
  Equal<RequestBodyFor<"createRegistrationToken">, components["schemas"]["CreateRegistrationToken"]>
>;
type _RegisterOAuthClientBody = Assert<
  Equal<RequestBodyFor<"registerOAuthClient">, components["schemas"]["OAuthClientMetadataRequest"]>
>;
type _RegisterOAuthClientResponse = Assert<
  Equal<OperationResponse<"registerOAuthClient">, components["schemas"]["OAuthClientRegistrationResponse"]>
>;
type _UpdateAppLimitBody = Assert<
  Equal<RequestBodyFor<"updateAppLimit">, components["schemas"]["UpdateAppLimit"]>
>;
type _ListAppsQuery = Assert<
  Equal<QueryParamsFor<"listApps">, { limit?: number; cursor?: string }>
>;
type _GetLimitsQuery = Assert<
  Equal<QueryParamsFor<"getLimits">, { app_id?: string; user_ref?: string }>
>;
type _CreateAppResponse = Assert<
  Equal<OperationResponse<"createApp">, components["schemas"]["ManagedAppInfo"]>
>;
type _CreatedOAuthClientSecretOptional = Assert<
  Equal<components["schemas"]["CreatedOAuthClient"]["secret"], string | null | undefined>
>;
type _ManagedKeySecretNotReturned = Assert<
  Equal<
    Extract<keyof components["schemas"]["ManagedApiKeyInfo"], "key" | "secret">,
    never
  >
>;
type _TranscribePolicyDraftHintsOptional = Assert<
  Equal<components["schemas"]["TranscribePolicy"]["draft_hints"], boolean | undefined>
>;
type _TranscribePolicyAlignWordsOptional = Assert<
  Equal<components["schemas"]["TranscribePolicy"]["align_words"], boolean | undefined>
>;
type _CreateJobResponse = Assert<
  Equal<OperationResponse<"createJob">, components["schemas"]["CreatedJob"]>
>;
type _GetConversationPath = Assert<
  Equal<PathParamsFor<"getConversation">, { conversation_id: string }>
>;
type _GetConversationRequestPath = Assert<
  Equal<OperationRequest<"getConversation">["path"], { conversation_id: string }>
>;
type _RecordingQuery = Assert<
  Equal<QueryParamsFor<"listRecordings">, { limit?: number; cursor?: string }>
>;
type _UploadAudioBody = Assert<Equal<RequestBodyFor<"uploadAudio">, BodyInit>>;
type _UploadAudioArgsRequired = Assert<
  Equal<OperationArgs<"uploadAudio">, [request: OperationRequest<"uploadAudio">]>
>;
type _RecordingAudioResponse = Assert<Equal<OperationResponse<"getRecordingAudio">, Response>>;
type _StreamTtsResponse = Assert<Equal<OperationResponse<"streamTts">, Response>>;
type _WebSocketResponse = Assert<Equal<OperationResponse<"attachSessionStream">, never>>;
type _DeleteRecordingResponse = Assert<Equal<OperationResponse<"deleteRecording">, void>>;
type _HealthResponse = Assert<Equal<OperationResponse<"health">, void>>;
type _HealthArgsOptional = Assert<
  Equal<OperationArgs<"health">, [request?: OperationRequest<"health">]>
>;
type _CreateJobArgsRequired = Assert<
  Equal<OperationArgs<"createJob">, [request: OperationRequest<"createJob">]>
>;
type _TranscriptUtteranceLanguage = Assert<
  Equal<
    components["schemas"]["TranscriptUtterance"]["language"],
    string | null | undefined
  >
>;
type _TranscriptUtteranceLanguageSource = Assert<
  Equal<
    components["schemas"]["TranscriptUtterance"]["language_source"],
    components["schemas"]["LanguageSource"] | null | undefined
  >
>;
type _TranscriptLanguages = Assert<
  Equal<components["schemas"]["Transcript"]["languages"], string[] | undefined>
>;

interface SnapshotParameter {
  name: string;
  in: string;
}

interface SnapshotOperation {
  operationId: string;
  summary?: string;
  tags?: string[];
  parameters?: SnapshotParameter[];
  requestBody?: { content?: Record<string, unknown> };
  responses?: Record<string, { content?: Record<string, unknown> }>;
  "x-websocket"?: boolean;
}

interface SnapshotDocument {
  paths: Record<string, Record<string, SnapshotOperation | undefined>>;
  components?: { schemas?: Record<string, unknown> };
}

const snapshot = JSON.parse(
  readFileSync(new URL("../openapi/public.json", import.meta.url), "utf8"),
) as SnapshotDocument;
const methods = ["GET", "POST", "PUT", "PATCH", "DELETE"];

function expectedOperations() {
  const expected = new Map<string, Record<string, unknown>>();
  for (const [path, pathItem] of Object.entries(snapshot.paths)) {
    for (const [rawMethod, rawOperation] of Object.entries(pathItem)) {
      const method = rawMethod.toUpperCase();
      if (!methods.includes(method) || !rawOperation) continue;
      const operation = rawOperation as SnapshotOperation;
      const parameters = operation.parameters ?? [];
      const requestContent = operation.requestBody?.content ?? {};
      const websocket = operation["x-websocket"] === true;
      const successStatus = websocket
        ? "101"
        : (Object.keys(operation.responses ?? {}).find((status) => /^2\d\d$/.test(status)) ??
          "200");
      expected.set(operation.operationId, {
        operationId: operation.operationId,
        method,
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
        responseContentType:
          Object.keys(operation.responses?.[successStatus]?.content ?? {})[0] ?? null,
        successStatus: Number(successStatus),
        websocket,
      });
    }
  }
  return expected;
}

describe("generated low-level operations", () => {
  test("every public OpenAPI method and path has a generated operation", () => {
    const expected = expectedOperations();
    expect(expected.size).toBe(116);
    expect(Object.keys(operations).sort()).toEqual([...expected.keys()].sort());

    const client = createGeneratedClient({
      baseUrl: "https://sap.example.com",
      fetch: async () => new Response(null, { status: 204 }),
    });
    expect(Object.keys(client).sort()).toEqual([...expected.keys()].sort());

    for (const [operationId, metadata] of Object.entries(operations)) {
      const expectedMetadata = expected.get(operationId);
      expect(expectedMetadata).toBeDefined();
      if (!expectedMetadata) continue;
      expect(metadata as Record<string, unknown>).toEqual(expectedMetadata);
      expect(metadata.operationId === operationId).toBe(true);
    }
    expect(new Set(Object.values(operations).map((metadata) => `${metadata.method} ${metadata.path}`)).size).toBe(
      expected.size,
    );
  });

  test("generated operation metadata stays in sync with api-types operations", () => {
    const apiTypesSource = readFileSync(new URL("../src/api-types.ts", import.meta.url), "utf8");
    const block = apiTypesSource.match(/export interface operations \{([\s\S]*?)\n\}/);
    expect(block).toBeTruthy();
    const apiOperationIds = [
      ...(block?.[1] ?? "").matchAll(/^ {4}([A-Za-z0-9_]+): \{$/gm),
    ].map((match) => match[1]);
    expect(apiOperationIds.sort()).toEqual(Object.keys(operations).sort());
  });

  test("generated client preserves low-level caller-owned headers and fetch", async () => {
    const calls: Array<{ url: string; init: RequestInit }> = [];
    const client = createGeneratedClient({
      baseUrl: "https://sap.example.com/",
      headers: { "x-caller": "base" },
      fetch: async (input, init) => {
        calls.push({ url: String(input), init: init ?? {} });
        if (String(input).endsWith("/v1/jobs")) {
          return new Response(JSON.stringify({ id: "job-1", queue: "default", priority: 0 }), {
            status: 200,
            headers: { "content-type": "application/json" },
          });
        }
        if (String(input).endsWith("/v1/recordings/rec-1")) {
          return new Response(null, { status: 204 });
        }
        return new Response(JSON.stringify({ id: "conversation-1" }), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      },
    });

    const job = await client.createJob({
      body: { audio_id: "audio-1" },
      headers: { "idempotency-key": "caller-key" },
    });
    expect(job).toEqual({ id: "job-1", queue: "default", priority: 0 });
    expect(calls[0]?.url).toBe("https://sap.example.com/v1/jobs");
    expect(calls[0]?.init.method).toBe("POST");
    const jobHeaders = new Headers(calls[0]?.init.headers);
    expect(jobHeaders.get("x-caller")).toBe("base");
    expect(jobHeaders.get("idempotency-key")).toBe("caller-key");
    expect(jobHeaders.get("authorization")).toBeNull();
    expect(calls[0]?.init.body).toBe(JSON.stringify({ audio_id: "audio-1" }));

    await client.getConversation({ path: { conversation_id: "a/b" } });
    expect(calls[1]?.url).toBe("https://sap.example.com/v1/conversations/a%2Fb");
    expect(calls[1]?.init.method).toBe("GET");

    await client.deleteRecording({ path: { recording_id: "rec-1" } });
    expect(calls[2]?.url).toBe("https://sap.example.com/v1/recordings/rec-1");
    expect(calls[2]?.init.method).toBe("DELETE");
    expect(calls).toHaveLength(3);
  });

  test("generated client does not retry failed requests", async () => {
    let calls = 0;
    const client = createGeneratedClient({
      baseUrl: "https://sap.example.com",
      fetch: async () => {
        calls++;
        return new Response("unavailable", { status: 503 });
      },
    });
    await expect(client.health()).rejects.toThrow("HTTP 503");
    expect(calls).toBe(1);
  });

  test("generated client sends binary uploads and returns raw streaming responses", async () => {
    const calls: Array<{ url: string; init: RequestInit }> = [];
    const bytes = new Uint8Array([1, 2, 3]);
    const client = createGeneratedClient({
      baseUrl: "https://sap.example.com",
      fetch: async (input, init) => {
        calls.push({ url: String(input), init: init ?? {} });
        if (String(input).includes("/v1/audio")) {
          return new Response(
            JSON.stringify({ id: "audio-1", size_bytes: 3, recording_id: "rec-1" }),
            { status: 200, headers: { "content-type": "application/json" } },
          );
        }
        if (String(input).endsWith("/v1/tts/stream")) {
          return new Response(bytes, {
            status: 202,
            headers: { "content-type": "audio/wav" },
          });
        }
        return new Response(bytes, {
          status: 206,
          headers: { "content-type": "application/octet-stream" },
        });
      },
    });

    const uploaded = await client.uploadAudio({ body: bytes });
    expect(uploaded).toEqual({ id: "audio-1", size_bytes: 3, recording_id: "rec-1" });
    expect(calls[0]?.init.body).toBe(bytes);
    expect(new Headers(calls[0]?.init.headers).get("content-type")).toBe(
      "application/octet-stream",
    );

    const tts = await client.streamTts({ body: { text: "hello" } });
    expect(tts).toBeInstanceOf(Response);
    expect(tts.status).toBe(202);
    expect(tts.headers.get("content-type")).toBe("audio/wav");
    expect(new Uint8Array(await tts.arrayBuffer())).toEqual(bytes);

    const audio = await client.getRecordingAudio({
      path: { recording_id: "rec-1" },
      headers: { range: "bytes=0-2" },
    });
    expect(audio).toBeInstanceOf(Response);
    expect(audio.status).toBe(206);
    expect(new Uint8Array(await audio.arrayBuffer())).toEqual(bytes);
  });

  test("generated client rejects WebSocket operations explicitly", async () => {
    let calls = 0;
    const client = createGeneratedClient({
      baseUrl: "https://sap.example.com",
      fetch: async () => {
        calls++;
        return new Response(null, { status: 204 });
      },
    });
    await expect(
      client.attachSessionStream({ path: { session_id: "session-1" } }),
    ).rejects.toThrow("requires a WebSocket connection");
    expect(calls).toBe(0);
  });
});

describe("generated Zod contracts", () => {
  test("every OpenAPI component schema has a generated Zod schema", () => {
    const names = Object.keys(snapshot.components?.schemas ?? {});
    expect(names.length).toBeGreaterThan(0);
    const schemas = generatedZod as Record<string, unknown>;
    for (const name of names) {
      expect(schemas[`${name}Schema`]).toBeDefined();
    }
  });

  test("generated schemas enforce strict request validation and webhook shapes", () => {
    expect(generatedZod.CreateSessionSchema.safeParse({ destination: "local", extra: true }).success).toBe(false);
    expect(generatedZod.CreateJobSchema.safeParse({ audio_id: "11111111-1111-4111-8111-111111111111", extra: true }).success).toBe(false);
    expect(generatedZod.CreateTurnSchema.safeParse({ text: "   " }).success).toBe(false);
    expect(
      generatedZod.CreateWebhookEndpointSchema.safeParse({
        url: "https://example.com/hook",
        event_types: ["job.created"],
      }).success,
    ).toBe(true);
    expect(
      generatedZod.CreateWebhookEndpointSchema.safeParse({
        url: "https://example.com/hook",
        event_types: ["job.canceled"],
      }).success,
    ).toBe(false);
    expect(
      generatedZod.JobCreatedEventDataSchema.safeParse({ job_id: "job-1", audio_id: null }).success,
    ).toBe(true);
    expect(
      generatedZod.WebhookEventEnvelopeSchema.safeParse({
        id: "evt_1",
        type: "job.created",
        createdAt: "2026-12-23T10:00:00.000Z",
        data: { job_id: "job-1", audio_id: null },
      }).success,
    ).toBe(true);
  });

  test("transcribe policy validates prompt and keyterms limits", () => {
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        prompt: "A board meeting about drug safety.",
        keyterms: ["CBT", { keys: ["CBT", "see BT"] }],
        find_replace: [
          { key: "CBT", value: "Cognitive Behavioral Therapy", replace: true, keys: ["see BT"] },
          { key: "cf.", value: "compare" },
        ],
        mode: "legal",
        filter_filler_words: true,
        align_words: false,
      }).success,
    ).toBe(true);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        expected_languages: ["en", "es-MX"],
      }).success,
    ).toBe(true);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({ expected_languages: [] }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({ expected_languages: ["x".repeat(33)] }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        language: "fr",
        expected_languages: ["en", "es"],
      }).success,
    ).toBe(true);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({ filter_filler_words: "yes" }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({ align_words: "yes" }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({ prompt: "x".repeat(513) }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        keyterms: Array.from({ length: 129 }, (_, index) => `term${index}`),
      }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({ keyterms: [{ keys: [] }] }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        keyterms: [{ keys: ["CBT"], extra: true }],
      }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({ keyterms: ["CBT"] }).success,
    ).toBe(true);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        find_replace: [{ key: "CBT", value: "Cognitive Behavioral Therapy" }],
      }).success,
    ).toBe(true);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        find_replace: [{ key: "CBT" }],
      }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        find_replace: Array.from({ length: 129 }, (_, index) => ({
          key: `term${index}`,
          value: "value",
        })),
      }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        find_replace: [{ key: "x".repeat(129), value: "value" }],
      }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        find_replace: [{ key: "key", value: "x".repeat(513) }],
      }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        find_replace: [
          {
            key: "key",
            value: "value",
            keys: Array.from({ length: 129 }, (_, index) => `k${index}`),
          },
        ],
      }).success,
    ).toBe(false);
  });

  test("speaker labels, channel settings, and candidate names validate", () => {
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        speaker_labels: { alice: "Clinician" },
        replace_labels_in_transcript: false,
        channel_speakers: [
          { speaker_ids: ["alice"], speaker_match_threshold: 0.8 },
          { speaker_labels: { bob: "Patient" }, replace_labels_in_transcript: true },
        ],
      }).success,
    ).toBe(true);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        channel_speakers: [{ speaker_match_threshold: 2 }],
      }).success,
    ).toBe(false);
    expect(
      generatedZod.CreateSpeakerSchema.safeParse({
        external_id: "alice",
        display_name: "Alice",
        candidate_names: ["Dr. Alice Smith", "Alice Smith"],
      }).success,
    ).toBe(true);
    expect(
      generatedZod.CreateSpeakerSchema.safeParse({
        external_id: "alice",
        candidate_names: ["x".repeat(129)],
      }).success,
    ).toBe(false);
    expect(
      generatedZod.CreateSpeakerSchema.safeParse({
        external_id: "alice",
        candidate_names: Array.from({ length: 129 }, (_, index) => `name-${index}`),
      }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        speaker_labels: { alice: "x".repeat(129) },
      }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        channel_speakers: Array.from({ length: 65 }, () => ({})),
      }).success,
    ).toBe(false);
    expect(
      generatedZod.TranscribePolicySchema.safeParse({
        channel_speakers: [{ speaker_labels: { alice: "x".repeat(129) } }],
      }).success,
    ).toBe(false);
  });

  test("generated Zod source is up to date with openapi/public.json", () => {
    const sdkRoot = fileURLToPath(new URL("..", import.meta.url));
    const result = Bun.spawnSync(["bun", "scripts/generate-zod.mjs", "--check"], {
      cwd: sdkRoot,
      stdout: "pipe",
      stderr: "pipe",
    });
    expect(result.exitCode).toBe(0);
  });

  test("transcript schema requires model provenance", () => {
    const base = {
      status: "final",
      language: "en",
      languages: ["en"],
      utterances: [],
    };
    expect(generatedZod.TranscriptSchema.safeParse(base).success).toBe(false);
    const parsed = generatedZod.TranscriptSchema.safeParse({
      ...base,
      model_provenance: [
        {
          model: "qwen3-asr",
          version: "1.7b",
          purpose: "asr",
          status: "failed",
          error: "timeout",
          manifest_id: null,
        },
      ],
    });
    expect(parsed.success).toBe(true);
    const withEvidence = generatedZod.TranscriptSchema.safeParse({
      ...base,
      model_provenance: [],
      language_evidence: { allowed_mass: 0.4, fallback_used: false, low_score: true },
    });
    expect(withEvidence.success).toBe(true);
    expect(
      generatedZod.TranscriptSchema.safeParse({
        ...base,
        model_provenance: [],
        language_evidence: { allowed_mass: 0.9 },
      }).success,
    ).toBe(false);
    const withAlignment = generatedZod.TranscriptSchema.safeParse({
      ...base,
      model_provenance: [
        {
          model: "aligner",
          version: "1",
          purpose: "alignment",
          status: "failed",
          error: "forced alignment failed for 1 utterances",
          manifest_id: "aligner-manifest",
        },
      ],
    });
    expect(withAlignment.success).toBe(true);
    expect(generatedZod.ModelPurposeSchema.safeParse("alignment").success).toBe(true);
  });

  test("transcript schema accepts legacy transcripts without language metadata", () => {
    const legacy = {
      status: "final",
      language: "en",
      model_provenance: [],
      utterances: [
        {
          id: "11111111-1111-4111-8111-111111111111",
          start_ms: 0,
          end_ms: 1000,
          text: "hello",
          speaker: null,
          words: [],
          agreement_score: null,
          confidence_score: null,
          flagged_for_review: false,
          flag_reasons: [],
          contested_spans: [],
        },
      ],
    };
    const parsed = generatedZod.TranscriptSchema.safeParse(legacy);
    expect(parsed.success).toBe(true);
    if (parsed.success) {
      expect(parsed.data.languages).toBeUndefined();
      expect(parsed.data.utterances[0]?.language).toBeUndefined();
      expect(parsed.data.utterances[0]?.language_source).toBeUndefined();
    }
  });

  test("transcript schema carries utterance language metadata", () => {
    const transcript = {
      status: "final",
      language: "en",
      languages: ["en", "fr"],
      model_provenance: [],
      utterances: [
        {
          id: "11111111-1111-4111-8111-111111111111",
          start_ms: 0,
          end_ms: 1000,
          text: "bonjour",
          speaker: null,
          words: [],
          agreement_score: null,
          confidence_score: null,
          flagged_for_review: false,
          flag_reasons: [],
          contested_spans: [],
          language: "fr",
          language_confidence: 1,
          language_source: "detected",
        },
      ],
    };
    const parsed = generatedZod.TranscriptSchema.safeParse(transcript);
    expect(parsed.success).toBe(true);
    if (parsed.success) {
      expect(parsed.data.utterances[0]?.language).toBe("fr");
      expect(parsed.data.utterances[0]?.language_source).toBe("detected");
      expect(parsed.data.languages).toEqual(["en", "fr"]);
    }
  });
});

const WRAPPER_EXCLUSIONS: Record<string, string> = {
  health: "raw health probe",
  ready: "raw readiness probe",
  metrics: "raw Prometheus metrics endpoint",
  clusterMetrics: "raw Prometheus GPU worker metrics endpoint",
  openapiPublic: "low-level OpenAPI document endpoint",
  attachConversationStream: "WebSocket conversation stream; caller connects directly",
  streamRecordingEvents: "WebSocket recording event stream",
  streamRecordingInput: "WebSocket recording input stream",
  attachSessionStream: "WebSocket session stream",
  clusterMetrics: "low-level cluster metrics endpoint",
  oauthAuthorizationServerMetadata: "OAuth metadata; token acquisition is handled by the OAuth credential helpers",
  oauthToken: "OAuth token endpoint; use the OAuth credential helpers",
  oauthAuthorize: "Browser redirect authorization is refused by the server",
  registerOAuthClient: "RFC 7591 registration endpoint; available through the low-level generated client",
  getRegisteredOAuthClient: "RFC 7592 read endpoint; available through the low-level generated client",
  updateRegisteredOAuthClient: "RFC 7592 update endpoint; available through the low-level generated client",
  deleteRegisteredOAuthClient: "RFC 7592 delete endpoint; available through the low-level generated client",
};

describe("SDK and OpenAPI contract sync", () => {
  test("webhook event enum and live-ticket union stay aligned with OpenAPI", () => {
    const eventSchema = snapshot.components?.schemas?.WebhookEventType as
      | { enum?: string[] }
      | undefined;
    expect(eventSchema?.enum).toEqual([...WEBHOOK_EVENT_TYPES]);
    expect(WEBHOOK_EVENT_TYPES).not.toContain("job.canceled");

    const liveTicket = snapshot.components?.schemas?.CreateLiveTicket as
      | { oneOf?: Array<{ properties?: Record<string, unknown> }> }
      | undefined;
    expect(liveTicket?.oneOf).toHaveLength(2);
    expect(JSON.stringify(liveTicket)).toContain("conversation");
    expect(JSON.stringify(liveTicket)).toContain("events");

    const createEndpoint = snapshot.components?.schemas?.CreateWebhookEndpoint as
      | { properties?: { event_types?: { items?: { $ref?: string } } } }
      | undefined;
    expect(createEndpoint?.properties?.event_types?.items?.$ref).toBe(
      "#/components/schemas/WebhookEventType",
    );
  });
});

describe("SDK wrapper coverage", () => {
  test("maps every public operation to a wrapper or an explicit low-level exclusion", () => {
    const indexSource = readFileSync(new URL("../src/index.ts", import.meta.url), "utf8");
    const callPattern =
      /transport\.(?:request|requestRaw)\s*\(\s*\{\s*method:\s*"(GET|POST|PUT|PATCH|DELETE)",\s*path:\s*(`[^`]+`|"[^"]+")/g;
    const wrapped = new Set<string>();
    for (const match of indexSource.matchAll(callPattern)) {
      const method = match[1];
      const rawPath = match[2].slice(1, -1);
      const normalizedPath = rawPath
        .replace(/\$\{(?:suffix|query)\}/g, "")
        .replace(/\$\{[^}]+\}/g, "{param}")
        .replace(/\{[^}]+\}/g, "{param}");
      const operation = Object.values(operations).find(
        (metadata) =>
          metadata.method === method &&
          metadata.path.replace(/\{[^}]+\}/g, "{param}") === normalizedPath,
      );
      expect(operation).toBeDefined();
      if (operation) wrapped.add(operation.operationId);
    }

    const allOperations = Object.keys(operations);
    const excluded = Object.keys(WRAPPER_EXCLUSIONS);
    const uncovered = allOperations.filter((operationId) => !wrapped.has(operationId)).sort();

    expect(allOperations).toHaveLength(116);
    expect(wrapped.size).toBe(100);
    expect(excluded).toHaveLength(16);
    expect(new Set(excluded).size).toBe(excluded.length);
    expect(wrapped.size + excluded.length).toBe(allOperations.length);
    expect(uncovered).toEqual([...excluded].sort());

    for (const [operationId, reason] of Object.entries(WRAPPER_EXCLUSIONS)) {
      expect(operationId in operations).toBe(true);
      expect(wrapped.has(operationId)).toBe(false);
      expect(reason.length).toBeGreaterThan(0);
    }
  });
});
