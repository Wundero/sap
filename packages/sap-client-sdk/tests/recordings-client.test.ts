import { afterEach, expect, test } from "bun:test";
import { MemoryStore } from "../src/opfs-store";
import { RecordingsClient } from "../src/recordings";
import { SdkTransport } from "../src/transport";
import { decodeUploadFrame } from "../src/upload-frame";

class AckingWebSocket {
  public static instances: AckingWebSocket[] = [];
  public readyState = 0;
  public readonly url: string;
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
    if (typeof data === "string") return;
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
  expect(await storage.getUnackedChunks()).toHaveLength(0);
  expect((await storage.getState()).highestAckedSequence).toBe(2);
  await uploader.finalize();
  expect(calls.some((call) => call.url.endsWith("/finalize"))).toBe(true);
  expect(uploader.getState().status).toBe("done");
  expect(uploader.getState().uploadedBytes).toBe(3000);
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
