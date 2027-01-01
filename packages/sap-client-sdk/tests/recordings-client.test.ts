import { afterEach, expect, test } from "bun:test";
import { MemoryStore } from "../src/opfs-store";
import { RecordingsClient } from "../src/recordings";
import { SdkTransport } from "../src/transport";
import { decodeUploadFrame } from "../src/upload-frame";

class AckingWebSocket {
  public static instances: AckingWebSocket[] = [];
  public readyState = 0;
  public readonly url: string;
  public readonly texts: string[] = [];
  public onopen: ((event: unknown) => void) | null = null;
  public onmessage: ((event: MessageEvent) => void) | null = null;
  public onerror: ((event: unknown) => void) | null = null;
  public onclose: ((event: CloseEvent) => void) | null = null;
  private nextSequence = 0;

  public constructor(url: string) {
    this.url = url;
    AckingWebSocket.instances.push(this);
    setTimeout(() => {
      this.readyState = 1;
      this.onopen?.({});
    }, 0);
  }

  public send(data: ArrayBuffer | string): void {
    if (typeof data === "string") {
      this.texts.push(data);
      return;
    }
    void decodeUploadFrame(data).then((frame) => {
      this.nextSequence = Math.max(this.nextSequence, frame.sequenceIndex + 1);
      this.onmessage?.({
        data: JSON.stringify({
          type: "chunk_ack",
          stream_id: frame.streamId,
          channel_index: frame.channelIndex,
          sequence_index: frame.sequenceIndex,
          watermark: this.nextSequence,
          bytes_acked: frame.payload.byteLength,
        }),
      } as MessageEvent);
    });
  }

  public close(): void {
    this.readyState = 3;
  }
}

const originalWebSocket = globalThis.WebSocket;

afterEach(() => {
  Object.defineProperty(globalThis, "WebSocket", {
    value: originalWebSocket,
    configurable: true,
    writable: true,
  });
  AckingWebSocket.instances = [];
});

test("uploader sends checksummed frames, resumes, and finalizes", async () => {
  Object.defineProperty(globalThis, "WebSocket", {
    value: AckingWebSocket,
    configurable: true,
    writable: true,
  });
  const calls: Array<{ url: string; body?: string }> = [];
  const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    calls.push({ url, body: typeof init?.body === "string" ? init.body : undefined });
    if (url.endsWith("/v1/live-tickets")) {
      return new Response(JSON.stringify({ ticket: "t1" }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }
    if (url.endsWith("/finalize")) {
      return new Response(JSON.stringify({ job_ids: ["j1"] }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }
    return new Response(JSON.stringify({ id: "r1", event_cursor: 0 }), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  const transport = new SdkTransport({
    baseUrl: "https://sap.test",
    fetch: fakeFetch,
    WebSocket: AckingWebSocket as unknown as typeof WebSocket,
  });
  const client = new RecordingsClient(transport);
  const storage = new MemoryStore();
  const bytes = new Uint8Array(3000).fill(7);
  const uploader = client.createUploader("r1", {
    bytes,
    chunkSizeBytes: 1024,
    storage,
  });
  await uploader.start();
  expect(AckingWebSocket.instances[0]?.url).toContain("/v1/recordings/r1/stream");
  expect(
    uploader.sendDraft({
      draft_id: "11111111-1111-4111-8111-111111111111",
      revision: 1,
      stream_id: 0,
      channel_index: 0,
      start_ms: 0,
      end_ms: 100,
      text: "draft",
    }),
  ).toBe(true);
  expect(
    AckingWebSocket.instances[0]?.texts.some(
      (text) => JSON.parse(text).type === "draft" && JSON.parse(text).draft.text === "draft",
    ),
  ).toBe(true);
  expect(await storage.getUnackedChunks()).toHaveLength(0);
  expect((await storage.getState()).highestAckedSequence).toBe(2);
  await uploader.finalize();
  expect(calls.some((call) => call.url.endsWith("/finalize"))).toBe(true);
  expect(uploader.getState().status).toBe("done");
  expect(uploader.getState().uploadedBytes).toBe(3000);
  await storage.init("r1");
  expect(await storage.getState()).toMatchObject({
    highestAckedSequence: -1,
    pendingChunks: [],
  });
});

test("recording deletion clears the matching local durable session", async () => {
  const calls: string[] = [];
  const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    calls.push(`${init?.method ?? "GET"} ${String(input)}`);
    return new Response(null, { status: 204 });
  }) as typeof fetch;
  const storage = new MemoryStore();
  const client = new RecordingsClient(new SdkTransport({ baseUrl: "https://sap.test", fetch: fakeFetch }), {
    createStorage: () => storage,
  });
  await storage.init("r-delete");
  await storage.appendChunk(new Uint8Array(16).buffer, 0);
  await client.delete("r-delete");
  expect(calls).toContain("DELETE https://sap.test/v1/recordings/r-delete");
  await storage.init("r-delete");
  expect((await storage.getState()).pendingChunks).toEqual([]);
});

test("recordings client maps REST endpoints and auth headers", async () => {
  const calls: Array<{ url: string; method?: string; headers: HeadersInit | undefined }> = [];
  const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(input), method: init?.method, headers: init?.headers });
    if (String(input).endsWith("/v1/recordings") && init?.method === "POST") {
      return new Response(JSON.stringify({ id: "r1" }), {
        status: 201,
        headers: { "Content-Type": "application/json" },
      });
    }
    return new Response(JSON.stringify({ items: [], next_cursor: null }), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  const client = new RecordingsClient(
    new SdkTransport({
      baseUrl: "https://sap.test",
      fetch: fakeFetch,
      credentials: { getAccessToken: () => "token-1" },
    }),
  );
  await client.create({ source: "live" });
  await client.list({ limit: 5, cursor: "abc" });
  expect(calls[0]?.url).toBe("https://sap.test/v1/recordings");
  expect((calls[0]?.headers as Record<string, string>).Authorization).toBe("Bearer token-1");
  expect(calls[1]?.url).toBe("https://sap.test/v1/recordings?limit=5&cursor=abc");
});


test("observer refreshes again when an event arrives during an in-flight refresh", async () => {
  let resolveFirst: ((response: Response) => void) | null = null;
  let calls = 0;
  const fakeFetch = (async () => {
    calls += 1;
    if (calls === 1) {
      return new Promise<Response>((resolve) => {
        resolveFirst = resolve;
      });
    }
    return new Response(
      JSON.stringify({ id: "r1", event_cursor: 2, status: "ready" }),
      { status: 200, headers: { "Content-Type": "application/json" } },
    );
  }) as typeof fetch;
  const client = new RecordingsClient(
    new SdkTransport({ baseUrl: "https://sap.test", fetch: fakeFetch }),
  );
  const observer = client.observe("r1");
  const first = observer.refresh();
  const second = observer.refresh();
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(calls).toBe(1);
  resolveFirst?.(
    new Response(JSON.stringify({ id: "r1", event_cursor: 1, status: "processing" }), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    }),
  );
  await Promise.all([first, second]);
  expect(calls).toBe(2);
  expect(observer.getState().snapshot?.status).toBe("ready");
  expect(observer.getState().cursor).toBe(2);
});

test("uploader fallback uses the transport fetch and getHeaders seam", async () => {
  class FailingWebSocket {
    public readyState = 0;
    public onopen: ((event: unknown) => void) | null = null;
    public onmessage: ((event: MessageEvent) => void) | null = null;
    public onerror: ((event: unknown) => void) | null = null;
    public onclose: ((event: CloseEvent) => void) | null = null;
    public constructor() {
      setTimeout(() => {
        this.readyState = 3;
        this.onerror?.({});
        this.onclose?.({ code: 1006 } as CloseEvent);
      }, 0);
    }
    public send(): void {}
    public close(): void {}
  }
  const headersSeen: Array<[string, string]> = [];
  let chunkCalls = 0;
  const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const headers = new Headers(init?.headers);
    for (const [key, value] of headers) {
      if (key === "x-tenant" || key === "authorization") headersSeen.push([key, value]);
    }
    if (url.endsWith("/v1/live-tickets")) {
      return new Response(JSON.stringify({ ticket: "t1" }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }
    if (url.endsWith("/finalize")) {
      return new Response(JSON.stringify({ job_ids: ["j1"] }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }
    chunkCalls += 1;
    return new Response(JSON.stringify({ type: "chunk_ack", watermark: chunkCalls }), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  const transport = new SdkTransport({
    baseUrl: "https://sap.test",
    fetch: fakeFetch,
    WebSocket: FailingWebSocket as unknown as typeof WebSocket,
    credentials: {
      getAccessToken: () => "token-1",
      getHeaders: () => ({ "X-Tenant": "tenant-a" }),
    },
  });
  const client = new RecordingsClient(transport);
  const uploader = client.createUploader("r1", {
    bytes: new Uint8Array(2048).fill(3),
    chunkSizeBytes: 1024,
    storage: new MemoryStore(),
    fallbackFailureThreshold: 1,
  });
  await uploader.start();
  expect(uploader.getState().path).toBe("fallback");
  expect(headersSeen).toContainEqual(["x-tenant", "tenant-a"]);
  expect(headersSeen).toContainEqual(["authorization", "Bearer token-1"]);
  await uploader.finalize();
  expect(uploader.getState().status).toBe("done");
});

test("observer mints a single-use events ticket per connection and includes auth headers", async () => {
  class ObserverWebSocket {
    public static instances: ObserverWebSocket[] = [];
    public readyState = 0;
    public readonly url: string;
    public readonly sent: unknown[] = [];
    public onopen: ((event: unknown) => void) | null = null;
    public onmessage: ((event: MessageEvent) => void) | null = null;
    public onerror: ((event: unknown) => void) | null = null;
    public onclose: ((event: CloseEvent) => void) | null = null;

    public constructor(url: string) {
      this.url = url;
      ObserverWebSocket.instances.push(this);
      setTimeout(() => {
        this.readyState = 1;
        this.onopen?.({});
      }, 0);
    }

    public send(data: unknown): void {
      this.sent.push(data);
    }

    public close(): void {
      this.readyState = 3;
      this.onclose?.({ code: 1000 } as CloseEvent);
    }
  }
  Object.defineProperty(globalThis, "WebSocket", {
    value: ObserverWebSocket,
    configurable: true,
    writable: true,
  });
  const ticketCalls: Array<{ authorization: string | null; body: string }> = [];
  const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.endsWith("/v1/live-tickets")) {
      const headers = new Headers(init?.headers);
      ticketCalls.push({
        authorization: headers.get("authorization"),
        body: String(init?.body ?? ""),
      });
      return new Response(JSON.stringify({ ticket: "events-ticket" }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }
    return new Response(JSON.stringify({ id: "r1", event_cursor: 0, status: "processing" }), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  const client = new RecordingsClient(
    new SdkTransport({
      baseUrl: "https://sap.test",
      fetch: fakeFetch,
      WebSocket: ObserverWebSocket as unknown as typeof WebSocket,
      credentials: { getAccessToken: () => "observer-token" },
    }),
  );
  const observer = client.observe("r1");
  await observer.connect();
  expect(ticketCalls).toHaveLength(1);
  expect(ticketCalls[0]?.authorization).toBe("Bearer observer-token");
  expect(JSON.parse(ticketCalls[0]?.body ?? "{}")).toEqual({
    resource_kind: "recording",
    resource_id: "r1",
    operation: "events",
  });
  const wsUrl = ObserverWebSocket.instances[0]?.url ?? "";
  expect(wsUrl).toBe("wss://sap.test/v1/recordings/r1/events/stream?after=0");
  expect(wsUrl).not.toContain("ticket=");
  expect(wsUrl).not.toContain("access_token");
  expect(JSON.parse(String(ObserverWebSocket.instances[0]?.sent[0] ?? "{}"))).toEqual({
    type: "authenticate",
    ticket: "events-ticket",
  });
  observer.close();
});

test("uploader abort during start sends no chunks and clears local storage", async () => {
  let releaseToken: ((value: string) => void) | null = null;
  const tokenGate = new Promise<string>((resolve) => {
    releaseToken = resolve;
  });
  const requests: string[] = [];
  const fakeFetch = (async (input: RequestInfo | URL) => {
    requests.push(String(input));
    return new Response(JSON.stringify({ id: "r1", event_cursor: 0 }), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  const transport = new SdkTransport({
    baseUrl: "https://sap.test",
    fetch: fakeFetch,
    WebSocket: AckingWebSocket as unknown as typeof WebSocket,
    credentials: { getAccessToken: () => tokenGate },
  });
  const client = new RecordingsClient(transport);
  const storage = new MemoryStore();
  const controller = new AbortController();
  const uploader = client.createUploader("r-abort", {
    bytes: new Uint8Array(3000).fill(1),
    chunkSizeBytes: 1024,
    storage,
    signal: controller.signal,
  });
  const starting = uploader.start();
  const deadline = Date.now() + 1000;
  let staged = 0;
  while (staged !== 3 && Date.now() < deadline) {
    try {
      staged = (await storage.getState()).pendingChunks.length;
    } catch {
      staged = 0;
    }
    if (staged !== 3) await new Promise((resolve) => setTimeout(resolve, 5));
  }
  expect(staged).toBe(3);
  controller.abort();
  releaseToken?.("late-token");
  await expect(starting).rejects.toMatchObject({ name: "AbortError" });
  expect(requests).toEqual([]);
  expect(AckingWebSocket.instances).toHaveLength(0);
  await storage.init("r-abort");
  expect((await storage.getState()).pendingChunks).toEqual([]);
});

test("uploader dispose aborts without flushing chunks or finalizing", async () => {
  class SilentWebSocket {
    public static instances: SilentWebSocket[] = [];
    public readyState = 0;
    public readonly sent: Array<unknown> = [];
    public onopen: ((event: unknown) => void) | null = null;
    public onmessage: ((event: MessageEvent) => void) | null = null;
    public onerror: ((event: unknown) => void) | null = null;
    public onclose: ((event: CloseEvent) => void) | null = null;
    public constructor() {
      SilentWebSocket.instances.push(this);
      setTimeout(() => {
        this.readyState = 1;
        this.onopen?.({});
      }, 0);
    }
    public send(data: unknown): void {
      this.sent.push(data);
    }
    public close(): void {
      this.readyState = 3;
    }
  }
  Object.defineProperty(globalThis, "WebSocket", {
    value: SilentWebSocket,
    configurable: true,
    writable: true,
  });
  const requests: string[] = [];
  const fakeFetch = (async (input: RequestInfo | URL) => {
    const url = String(input);
    requests.push(url);
    if (url.endsWith("/v1/live-tickets")) {
      return new Response(JSON.stringify({ ticket: "t1" }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }
    return new Response(JSON.stringify({}), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  const client = new RecordingsClient(
    new SdkTransport({
      baseUrl: "https://sap.test",
      fetch: fakeFetch,
      WebSocket: SilentWebSocket as unknown as typeof WebSocket,
    }),
  );
  const storage = new MemoryStore();
  const uploader = client.createUploader("r-dispose", {
    bytes: new Uint8Array(3000).fill(2),
    chunkSizeBytes: 1024,
    storage,
  });
  const starting = uploader.start();
  const binaryCount = () =>
    SilentWebSocket.instances[0]?.sent.filter((data) => typeof data !== "string").length ?? 0;
  const deadline = Date.now() + 1000;
  while (binaryCount() !== 3 && Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  const socket = SilentWebSocket.instances[0]!;
  expect(binaryCount()).toBe(3);
  uploader.dispose();
  await expect(starting).rejects.toMatchObject({ name: "AbortError" });
  const sentAfterDispose = socket.sent.length;
  await new Promise((resolve) => setTimeout(resolve, 60));
  expect(socket.sent).toHaveLength(sentAfterDispose);
  expect(requests.some((url) => url.endsWith("/finalize"))).toBe(false);
  expect(requests.some((url) => url.endsWith("/chunks"))).toBe(false);
  await storage.init("r-dispose");
  expect((await storage.getState()).pendingChunks).toEqual([]);
});

test("uploader abort during a pending WebSocket connect settles promptly", async () => {
  class PendingWebSocket {
    public static instances: PendingWebSocket[] = [];
    public readyState = 0;
    public readonly sent: Array<unknown> = [];
    public onopen: ((event: unknown) => void) | null = null;
    public onmessage: ((event: MessageEvent) => void) | null = null;
    public onerror: ((event: unknown) => void) | null = null;
    public onclose: ((event: CloseEvent) => void) | null = null;
    public constructor() {
      PendingWebSocket.instances.push(this);
    }
    public send(data: unknown): void {
      this.sent.push(data);
    }
    public close(): void {
      this.readyState = 3;
    }
  }
  Object.defineProperty(globalThis, "WebSocket", {
    value: PendingWebSocket,
    configurable: true,
    writable: true,
  });
  const fakeFetch = (async (input: RequestInfo | URL) => {
    if (String(input).endsWith("/v1/live-tickets")) {
      return new Response(JSON.stringify({ ticket: "t1" }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }
    return new Response(JSON.stringify({}), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  const client = new RecordingsClient(
    new SdkTransport({
      baseUrl: "https://sap.test",
      fetch: fakeFetch,
      WebSocket: PendingWebSocket as unknown as typeof WebSocket,
    }),
  );
  const controller = new AbortController();
  const uploader = client.createUploader("r-connect-abort", {
    bytes: new Uint8Array(2048).fill(4),
    chunkSizeBytes: 1024,
    storage: new MemoryStore(),
    signal: controller.signal,
  });
  const starting = uploader.start();
  const deadline = Date.now() + 1000;
  while (PendingWebSocket.instances.length === 0 && Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  expect(PendingWebSocket.instances).toHaveLength(1);
  const startedAt = Date.now();
  controller.abort();
  await expect(starting).rejects.toMatchObject({ name: "AbortError" });
  expect(Date.now() - startedAt).toBeLessThan(1000);
  expect(PendingWebSocket.instances[0]?.sent).toEqual([]);
});

test("proxy asset resolver injects credential provider headers", async () => {
  const { createProxyAssetResolver } = await import("../src/local");
  const seen: Array<{ url: string; authorization: string | null; tenant: string | null }> = [];
  const resolver = createProxyAssetResolver("https://sap.test/", "m1", {
    fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
      const headers = new Headers(init?.headers);
      seen.push({
        url: String(input),
        authorization: headers.get("authorization"),
        tenant: headers.get("x-tenant"),
      });
      return new Response(new Uint8Array([1, 2, 3]), { status: 200 });
    }) as typeof fetch,
    credentials: {
      getAccessToken: () => "model-token",
      getHeaders: () => ({ "X-Tenant": "tenant-a" }),
    },
  });
  expect(await resolver.url("model.bin")).toBe(
    "https://sap.test/v1/models/m1/files/model.bin",
  );
  const bytes = await resolver.bytes?.("model.bin");
  expect([...new Uint8Array(bytes ?? new ArrayBuffer(0))]).toEqual([1, 2, 3]);
  expect(seen[0]).toEqual({
    url: "https://sap.test/v1/models/m1/files/model.bin",
    authorization: "Bearer model-token",
    tenant: "tenant-a",
  });
});
