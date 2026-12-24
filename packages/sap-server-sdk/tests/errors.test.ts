import { describe, expect, test } from "bun:test";

import { SapApiError, SapConnectionError, createSapClient } from "../src/index";

function json(status: number, body: unknown, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json", ...headers },
  });
}

describe("errors, timeouts, and streaming cancellation", () => {
  test("parses structured and legacy server error bodies consistently", async () => {
    const responses = [
      json(
        429,
        {
          error: {
            code: "quota_exceeded",
            message: "Monthly audio limit reached",
            request_id: "req-body",
            details: { dimension: "audio_seconds" },
          },
        },
        { "x-request-id": "req-header" },
      ),
      json(409, {
        error: "idempotency_conflict",
        message: "Idempotency key was reused with different input",
        request_id: "req-flat",
        details: { field: "audio_id" },
      }),
      json(429, {
        error: "quota_exceeded",
        dimension: "tts_characters_month",
        retry_at: null,
      }),
      new Response("gateway unavailable", { status: 502, headers: { "x-request-id": "req-raw" } }),
      new Response("denied", { status: 401 }),
    ];
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      retry: { maxAttempts: 1 },
      fetch: async () => responses.shift() ?? new Response(null, { status: 500 }),
    });

    await expect(client.jobs.get("job-1")).rejects.toMatchObject({
      name: "SapApiError",
      status: 429,
      code: "quota_exceeded",
      message: "Monthly audio limit reached",
      requestId: "req-header",
      details: { dimension: "audio_seconds" },
    });

    await expect(client.jobs.get("job-1")).rejects.toMatchObject({
      status: 409,
      code: "idempotency_conflict",
      message: "Idempotency key was reused with different input",
      requestId: "req-flat",
      details: { field: "audio_id" },
    });

    let quotaError: SapApiError | undefined;
    try {
      await client.jobs.get("job-1");
    } catch (error) {
      if (error instanceof SapApiError) quotaError = error;
    }
    expect(quotaError).toMatchObject({
      status: 429,
      code: "quota_exceeded",
      message: "quota_exceeded",
      details: { error: "quota_exceeded", dimension: "tts_characters_month", retry_at: null },
    });

    await expect(client.jobs.get("job-1")).rejects.toMatchObject({
      status: 502,
      code: "request_failed",
      message: "SAP request failed with HTTP 502",
      requestId: "req-raw",
      details: null,
    });

    await expect(client.jobs.get("job-1")).rejects.toMatchObject({
      status: 401,
      code: "unauthorized",
      message: "SAP rejected the credential",
      requestId: null,
      details: null,
    });
  });

  test("supports a per-call timeoutMs override", async () => {
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      timeoutMs: 10_000,
      retry: { maxAttempts: 1 },
      fetch: async (_input, init) =>
        await new Promise<Response>((_resolve, reject) => {
          init?.signal?.addEventListener(
            "abort",
            () => reject(init.signal?.reason),
            { once: true },
          );
        }),
    });
    const started = Date.now();
    await expect(client.jobs.get("slow", { timeoutMs: 20 })).rejects.toBeInstanceOf(
      SapConnectionError,
    );
    expect(Date.now() - started).toBeLessThan(1_000);
  });

  test("rejects stalled JSON response bodies when the timeout expires", async () => {
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      timeoutMs: 25,
      retry: { maxAttempts: 1 },
      fetch: async () =>
        new Response(
          new ReadableStream<Uint8Array>({
            start(controller) {
              controller.enqueue(new TextEncoder().encode("{"));
            },
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        ),
    });
    const started = Date.now();
    await expect(client.jobs.get("slow")).rejects.toBeInstanceOf(SapConnectionError);
    expect(Date.now() - started).toBeLessThan(1_000);
  });

  test("propagates caller abort while reading a JSON response body", async () => {
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      timeoutMs: 10_000,
      retry: { maxAttempts: 1 },
      fetch: async () =>
        new Response(
          new ReadableStream<Uint8Array>({
            start(controller) {
              controller.enqueue(new TextEncoder().encode("{"));
            },
          }),
          { status: 200, headers: { "content-type": "application/json" } },
        ),
    });
    const controller = new AbortController();
    setTimeout(() => controller.abort(), 10);
    await expect(client.jobs.get("slow", { signal: controller.signal })).rejects.toMatchObject({
      name: "AbortError",
    });
  });

  test("retries and refreshes raw GET requests", async () => {
    let calls = 0;
    let token = "first";
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: async () => token,
      retry: { maxAttempts: 3, baseDelayMs: 0 },
      fetch: async (_input, init) => {
        calls++;
        expect(new Headers(init?.headers).get("idempotency-key")).toBeNull();
        if (calls === 1) {
          token = "second";
          return json(401, { error: "unauthorized" });
        }
        if (calls === 2) {
          return new Response("unavailable", { status: 503 });
        }
        return new Response(new Uint8Array([1, 2, 3]), {
          status: 200,
          headers: { "content-type": "application/octet-stream" },
        });
      },
    });
    const response = await client.models.file("whisper", "model.bin");
    expect(calls).toBe(3);
    expect(response.status).toBe(200);
    expect(Array.from(new Uint8Array(await response.arrayBuffer()))).toEqual([1, 2, 3]);
  });

  test("propagates abort signals into raw response streams", async () => {
    const encoder = new TextEncoder();
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      fetch: async () =>
        new Response(
          new ReadableStream<Uint8Array>({
            start(controller) {
              controller.enqueue(encoder.encode("first-chunk"));
            },
          }),
          {
            status: 202,
            headers: { "content-type": "audio/wav", "x-tts-request-id": "tts-1" },
          },
        ),
    });
    const controller = new AbortController();
    const response = await client.tts.stream(
      { text: "hello" },
      { signal: controller.signal },
    );
    expect(response.headers.get("content-type")).toBe("audio/wav");
    const reader = response.body!.getReader();
    const first = await reader.read();
    expect(new TextDecoder().decode(first.value)).toBe("first-chunk");
    controller.abort();
    await expect(reader.read()).rejects.toMatchObject({ name: "AbortError" });
  });
});
