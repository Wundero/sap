import { describe, expect, test } from "bun:test";

import { SapApiError, createSapClient } from "../src/index";

const jobInput = { audio_id: "11111111-1111-4111-8111-111111111111" };

function json(status: number, body: unknown = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

describe("managed client", () => {
  test("retries an idempotent mutation with the same generated key", async () => {
    const keys: string[] = [];
    let calls = 0;
    const client = createSapClient({
      baseUrl: "https://sap.example.com/",
      credential: "sapk_test",
      retry: { baseDelayMs: 0 },
      fetch: async (input, init) => {
        calls++;
        keys.push(new Headers(init?.headers).get("idempotency-key")!);
        expect(String(input)).toBe("https://sap.example.com/v1/jobs");
        expect(init?.method).toBe("POST");
        if (calls === 1) return new Response(null, { status: 503, headers: { "retry-after": "0" } });
        return json(200, { id: "job-1", queue: "default", priority: 0 });
      },
    });
    const job = await client.jobs.create(jobInput);
    expect(job.id).toBe("job-1");
    expect(calls).toBe(2);
    expect(keys[0]).toBeTruthy();
    expect(keys[0]).toBe(keys[1]);

    await client.jobs.create(jobInput);
    expect(keys[2]).not.toBe(keys[0]);
  });

  test("uses an explicit key and does not retry a non-idempotent conflict", async () => {
    const keys: string[] = [];
    let calls = 0;
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      fetch: async (_input, init) => {
        calls++;
        keys.push(new Headers(init?.headers).get("idempotency-key")!);
        return json(409, { error: "idempotency key was already used with different input" });
      },
    });
    await expect(
      client.jobs.create(jobInput, { idempotencyKey: "caller-key" }),
    ).rejects.toBeInstanceOf(SapApiError);
    expect(calls).toBe(1);
    expect(keys).toEqual(["caller-key"]);
  });

  test("refreshes a rejected credential once and reuses the mutation key", async () => {
    const keys: string[] = [];
    const auth: string[] = [];
    let token = "first";
    let calls = 0;
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: async () => token,
      fetch: async (_input, init) => {
        calls++;
        const headers = new Headers(init?.headers);
        auth.push(headers.get("authorization")!);
        keys.push(headers.get("idempotency-key")!);
        if (calls === 1) {
          token = "second";
          return json(401, { error: "unauthorized" });
        }
        return json(200, { id: "job-1", queue: "default", priority: 0 });
      },
    });
    await client.jobs.create(jobInput);
    expect(auth).toEqual(["Bearer first", "Bearer second"]);
    expect(keys[0]).toBe(keys[1]);
  });

  test("non-idempotent mutations ignore caller keys and do not retry or refresh", async () => {
    const seen: Array<{ url: string; key: string | null; auth: string | null }> = [];
    let token = "first";
    let calls = 0;
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: async () => token,
      retry: { maxAttempts: 3, baseDelayMs: 0 },
      fetch: async (input, init) => {
        calls++;
        const headers = new Headers(init?.headers);
        seen.push({
          url: String(input),
          key: headers.get("idempotency-key"),
          auth: headers.get("authorization"),
        });
        token = "second";
        return json(503, { error: "unavailable" });
      },
    });
    await expect(
      client.recordings.finalize(
        "rec-1",
        { checksum_sha256: "a".repeat(64) },
        { idempotencyKey: "caller-key" },
      ),
    ).rejects.toMatchObject({ status: 503 });
    expect(calls).toBe(1);
    expect(seen).toEqual([
      {
        url: "https://sap.example.com/v1/recordings/rec-1/finalize",
        key: null,
        auth: "Bearer first",
      },
    ]);

    let deleteCalls = 0;
    let deleteToken = "first";
    const deleteClient = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: async () => deleteToken,
      fetch: async (_input, init) => {
        deleteCalls++;
        const headers = new Headers(init?.headers);
        expect(headers.get("idempotency-key")).toBeNull();
        deleteToken = "second";
        return json(401, { error: "unauthorized" });
      },
    });
    await expect(
      deleteClient.recordings.delete("rec-1", { idempotencyKey: "caller-key" }),
    ).rejects.toMatchObject({ status: 401 });
    expect(deleteCalls).toBe(1);
  });

  test("caps Retry-After delays by maxDelayMs", async () => {
    let calls = 0;
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      retry: { maxAttempts: 2, baseDelayMs: 0, maxDelayMs: 20 },
      fetch: async () => {
        calls++;
        if (calls === 1) {
          return new Response(null, { status: 503, headers: { "retry-after": "3600" } });
        }
        return json(200, { id: "job-1", queue: "default", priority: 0 });
      },
    });
    const started = Date.now();
    const job = await client.jobs.create(jobInput);
    expect(job.id).toBe("job-1");
    expect(Date.now() - started).toBeLessThan(1_000);
  });

  test("creates and revokes recording grants and creates live tickets", async () => {
    const requests: Array<{ url: string; method: string; auth: string | null; body: unknown }> = [];
    const client = createSapClient({
      baseUrl: "https://sap.example.com/",
      credential: "sapk_test",
      fetch: async (input, init) => {
        const headers = new Headers(init?.headers);
        requests.push({
          url: String(input),
          method: init?.method ?? "GET",
          auth: headers.get("authorization"),
          body: init?.body ? JSON.parse(String(init.body)) : undefined,
        });
        if (String(input).includes("/grants/")) return json(200, { revoked: true });
        if (String(input).endsWith("/grants")) {
          return json(200, { id: "grant-1", token: "sapg_secret", user_ref: "user-1" });
        }
        return json(200, { ticket: "sapt_secret", url: "/v1/recordings/rec-1/stream?ticket=sapt_secret", expires_in_seconds: 90 });
      },
    });

    const grant = await client.grants.createRecordingGrant("rec-1", {
      user_ref: "user-1",
      role: "member",
      scopes: ["jobs:read", "audio:write"],
      ttl_seconds: 300,
    });
    expect(grant).toEqual({ id: "grant-1", token: "sapg_secret", user_ref: "user-1" });

    await client.grants.revokeGrant("grant-1");
    const ticket = await client.grants.createLiveTicket({
      resource_kind: "recording",
      resource_id: "22222222-2222-4222-8222-222222222222",
      operation: "stream",
    });
    expect(ticket.expires_in_seconds).toBe(90);

    expect(requests).toEqual([
      {
        url: "https://sap.example.com/v1/recordings/rec-1/grants",
        method: "POST",
        auth: "Bearer sapk_test",
        body: { user_ref: "user-1", role: "member", scopes: ["jobs:read", "audio:write"], ttl_seconds: 300 },
      },
      {
        url: "https://sap.example.com/v1/grants/grant-1",
        method: "DELETE",
        auth: "Bearer sapk_test",
        body: undefined,
      },
      {
        url: "https://sap.example.com/v1/live-tickets",
        method: "POST",
        auth: "Bearer sapk_test",
        body: { resource_kind: "recording", resource_id: "22222222-2222-4222-8222-222222222222", operation: "stream" },
      },
    ]);
  });

  test("streams TTS audio without parsing JSON or retrying", async () => {
    let calls = 0;
    const auth: Array<string | null> = [];
    const client = createSapClient({
      baseUrl: "https://sap.example.com/",
      credential: async () => "sapk_stream",
      retry: { maxAttempts: 3, baseDelayMs: 0 },
      fetch: async (input, init) => {
        calls++;
        auth.push(new Headers(init?.headers).get("authorization"));
        expect(String(input)).toBe("https://sap.example.com/v1/tts/stream");
        expect(init?.method).toBe("POST");
        expect(new Headers(init?.headers).get("idempotency-key")).toBeNull();
        expect(JSON.parse(String(init?.body))).toEqual({ text: "hello", voice: "default" });
        return new Response(
          new ReadableStream({
            start(controller) {
              controller.enqueue(new TextEncoder().encode("wav-bytes"));
              controller.close();
            },
          }),
          {
            status: 202,
            headers: { "content-type": "audio/wav", "x-tts-request-id": "tts-1" },
          },
        );
      },
    });

    const response = await client.tts.stream({ text: "hello", voice: "default" });
    expect(response.status).toBe(202);
    expect(response.headers.get("content-type")).toBe("audio/wav");
    expect(response.headers.get("x-tts-request-id")).toBe("tts-1");
    expect(await response.text()).toBe("wav-bytes");
    expect(calls).toBe(1);
    expect(auth).toEqual(["Bearer sapk_stream"]);
  });

  test("does not retry a failed TTS stream", async () => {
    let calls = 0;
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      retry: { maxAttempts: 3, baseDelayMs: 0 },
      fetch: async () => {
        calls++;
        return json(503, { error: "tts unavailable" });
      },
    });
    await expect(client.tts.stream({ text: "hello" })).rejects.toMatchObject({
      status: 503,
      code: "tts unavailable",
    });
    expect(calls).toBe(1);
  });

  test("validates inputs before sending and supports cancellation", async () => {
    let called = false;
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      fetch: async () => {
        called = true;
        return json(200, []);
      },
    });
    await expect(
      client.webhooks.create({ url: "not a url", event_types: ["job.created"] }),
    ).rejects.toThrow();
    expect(called).toBe(false);

    const controller = new AbortController();
    controller.abort();
    await expect(client.jobs.get("missing", { signal: controller.signal })).rejects.toMatchObject({
      name: "AbortError",
    });
  });
});
