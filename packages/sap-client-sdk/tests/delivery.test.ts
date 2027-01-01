import { afterEach, beforeEach, expect, test } from "bun:test";
import { encodeFrame, FRAME_AUDIO } from "../src/framing";
import { MemoryStore } from "../src/opfs-store";
import { DeliveryManager } from "../src/delivery";
import type { DeliveryConfig } from "../src/delivery";
import { FallbackPath } from "../src/fallback-path";
import { PrimaryPath } from "../src/primary-path";
import type { DeliveryPath } from "../src/types";
import { decodeUploadFrame } from "../src/upload-frame";

const WS_OPEN = 1;

/** Build a frame carrying a single-byte payload equal to its sequence index. */
function frame(seq: number): ArrayBuffer {
  return encodeFrame(seq, Uint8Array.of(seq).buffer, FRAME_AUDIO);
}

/** A configurable fake WebSocket, driven per-test via `wsBehavior`. */
type WsBehavior = (ws: FakeWebSocket) => void;

class FakeWebSocket {
  public static readonly instances: FakeWebSocket[] = [];

  public readyState = 0;
  public readonly url: string;
  public readonly sent: Array<ArrayBuffer | string> = [];
  public onopen: ((event: unknown) => void) | null = null;
  public onmessage: ((event: MessageEvent) => void) | null = null;
  public onerror: ((event: unknown) => void) | null = null;
  public onclose: ((event: CloseEvent) => void) | null = null;

  public constructor(url: string) {
    this.url = url;
    FakeWebSocket.instances.push(this);
    const behavior = wsBehavior;
    setTimeout(() => behavior(this), 0);
  }

  public send(data: ArrayBuffer | string): void {
    this.sent.push(data);
  }

  public close(): void {
    if (this.readyState === 3) return;
    this.readyState = 3;
    this.onclose?.({ code: 1000 } as CloseEvent);
    this.detach();
  }

  public open(): void {
    this.readyState = WS_OPEN;
    this.onopen?.({});
  }

  public fail(code = 1006): void {
    this.readyState = 3;
    this.onerror?.({});
    this.onclose?.({ code } as CloseEvent);
    this.detach();
  }

  public message(data: unknown): void {
    this.onmessage?.({ data } as MessageEvent);
  }

  private detach(): void {
    this.onopen = null;
    this.onmessage = null;
    this.onerror = null;
    this.onclose = null;
  }
}

const defaultWsBehavior: WsBehavior = (ws) => ws.open();
let wsBehavior: WsBehavior = defaultWsBehavior;

function stubWebSocket(): void {
  Object.defineProperty(globalThis, "WebSocket", { value: FakeWebSocket, configurable: true, writable: true });
}

function stubFetch(impl: typeof fetch): void {
  const wrapped = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/v1/live-tickets")) {
      const headers = (init?.headers ?? {}) as Record<string, string>;
      return jsonResponse(200, { ticket: `ticket:${headers.Authorization ?? ""}` });
    }
    return impl(input, init);
  }) as typeof fetch;
  Object.defineProperty(globalThis, "fetch", { value: wrapped, configurable: true, writable: true });
}

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

/** Sleep that records every delay and resolves almost immediately. */
function recordingSleep(records: number[]): (ms: number) => Promise<void> {
  return (ms: number): Promise<void> => {
    records.push(ms);
    return new Promise((resolve) => setTimeout(resolve, 1));
  };
}

async function until(predicate: () => boolean | Promise<boolean>, timeoutMs = 2000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!(await predicate())) {
    if (Date.now() > deadline) throw new Error("condition not met within timeout");
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}

function makeConfig(overrides: Partial<DeliveryConfig> = {}): { config: DeliveryConfig; store: MemoryStore } {
  const store = new MemoryStore();
  const config: DeliveryConfig = {
    sessionId: "s1",
    accessToken: "token-1",
    primaryUrl: "ws://primary.test",
    fallbackUrl: "https://fallback.test",
    opfsStore: store,
    ...overrides,
  };
  return { config, store };
}

const managers: DeliveryManager[] = [];

function makeManager(config: DeliveryConfig, sleeps: number[] = []): DeliveryManager {
  const manager = new DeliveryManager(config, {
    sleep: recordingSleep(sleeps),
    stopFlushDeadlineMs: 80,
  });
  managers.push(manager);
  return manager;
}

const originalWebSocket = globalThis.WebSocket;
const originalFetch = globalThis.fetch;

beforeEach(() => {
  wsBehavior = defaultWsBehavior;
  FakeWebSocket.instances.length = 0;
  stubFetch(async () => jsonResponse(500, { error: "unexpected" }));
});

afterEach(async () => {
  while (managers.length > 0) {
    const manager = managers.pop();
    if (manager !== undefined) await manager.stop();
  }
  Object.defineProperty(globalThis, "WebSocket", { value: originalWebSocket, configurable: true, writable: true });
  Object.defineProperty(globalThis, "fetch", { value: originalFetch, configurable: true, writable: true });
});

test("test_primary_path_ack_prunes_opfs", async () => {
  stubWebSocket();
  const { config, store } = makeConfig();
  await store.init("s1");
  for (let seq = 0; seq < 5; seq++) await store.appendChunk(frame(seq));
  wsBehavior = (ws) => {
    ws.open();
    ws.message(JSON.stringify({ type: "ack", watermark: 0 }));
  };
  const manager = makeManager(config);
  await manager.start();
  const ws = FakeWebSocket.instances[0];
  if (ws === undefined) throw new Error("no websocket instance");
  await until(() => ws.sent.length >= 5);
  ws.message(JSON.stringify({ type: "ack", watermark: 5 }));
  await until(async () => (await store.getState()).highestAckedSequence === 4);
  expect((await store.getState()).pendingChunks).toEqual([]);
});

test("test_fallback_path_200_acks_chunk", async () => {
  const calls: { url: string; method: string | undefined; headers: Record<string, string>; body: ArrayBuffer }[] = [];
  stubFetch(async (input: RequestInfo | URL, init?: RequestInit) => {
    calls.push({
      url: String(input),
      method: init?.method,
      headers: init?.headers as Record<string, string>,
      body: init?.body as ArrayBuffer,
    });
    return jsonResponse(200, { ack: true, watermark: 1 });
  });

  const acks: number[] = [];
  const errors: unknown[] = [];
  const path = new FallbackPath(
    "https://fallback.test",
    "s1",
    "token-1",
    (watermark) => acks.push(watermark),
    (error) => errors.push(error),
  );
  await path.sendChunk(frame(0));

  expect(acks).toEqual([1]);
  expect(errors).toEqual([]);
  expect(calls).toHaveLength(1);
  expect(calls[0]?.url).toBe("https://fallback.test/v1/recordings/s1/chunks");
  expect(calls[0]?.method).toBe("POST");
  expect(calls[0]?.headers.Authorization).toBe("Bearer token-1");
  expect(calls[0]?.headers["Content-Type"]).toBe("application/octet-stream");
  const wire = await decodeUploadFrame(calls[0]?.body ?? new ArrayBuffer(0));
  expect([...new Uint8Array(wire.payload)]).toEqual([0]);
});

test("test_primary_failure_switches_to_fallback_after_threshold", async () => {
  stubWebSocket();
  stubFetch(async () => {
    throw new Error("down");
  });
  const pathChanges: DeliveryPath[] = [];
  const { config, store } = makeConfig({ onPathChanged: (path) => pathChanges.push(path) });
  await store.init("s1");
  await store.appendChunk(frame(0));
  wsBehavior = (ws) => ws.fail();
  const manager = makeManager(config);
  await manager.start();
  await until(() => manager.getState().activePath === "fallback");
  expect(pathChanges).toContain("fallback");
  expect(FakeWebSocket.instances.length).toBeLessThanOrEqual(10);
});

test("test_should_fallback_custom_predicate_overrides_threshold", async () => {
  stubWebSocket();
  stubFetch(async () => {
    throw new Error("down");
  });
  const pathChanges: DeliveryPath[] = [];
  const { config } = makeConfig({
    shouldFallback: (state) => state.consecutiveFailures >= 3,
    onPathChanged: (path) => pathChanges.push(path),
  });
  wsBehavior = (ws) => ws.fail();
  const manager = makeManager(config);
  await manager.start();
  await until(() => manager.getState().activePath === "fallback");
  expect(pathChanges).toContain("fallback");
  expect(FakeWebSocket.instances.length).toBe(3);
});

test("test_should_fallback_custom_predicate_false_stays_on_primary", async () => {
  stubWebSocket();
  const { config } = makeConfig({ shouldFallback: () => false });
  wsBehavior = (ws) => ws.fail();
  const manager = makeManager(config);
  await manager.start();
  await new Promise((resolve) => setTimeout(resolve, 60));
  expect(manager.getState().activePath).toBe("primary");
  expect(FakeWebSocket.instances.length).toBeGreaterThan(3);
});

test("test_fallback_periodic_primary_check_recovers", async () => {
  stubWebSocket();
  stubFetch(async () => {
    throw new Error("down");
  });
  const pathChanges: DeliveryPath[] = [];
  const { config } = makeConfig({
    fallbackFailureThreshold: 2,
    primaryRecoveryIntervalMs: 15,
    onPathChanged: (path) => pathChanges.push(path),
  });
  let attemptCount = 0;
  wsBehavior = (ws) => {
    attemptCount += 1;
    if (attemptCount <= 3) ws.fail();
    else ws.open();
  };
  const manager = makeManager(config);
  await manager.start();
  await until(() => manager.getState().activePath === "fallback");
  await until(() => manager.getState().activePath === "primary", 3000);
  expect(pathChanges).toEqual(["fallback", "primary"]);
});

test("test_fallback_failure_no_further_tier", async () => {
  stubWebSocket();
  let fetchCalls = 0;
  stubFetch(async () => {
    fetchCalls += 1;
    throw new Error("down");
  });
  const { config, store } = makeConfig({ fallbackFailureThreshold: 1 });
  await store.init("s1");
  await store.appendChunk(frame(0));
  wsBehavior = (ws) => ws.fail();
  const sleeps: number[] = [];
  const manager = makeManager(config, sleeps);
  await manager.start();
  await until(() => manager.getState().activePath === "fallback");
  await new Promise((resolve) => setTimeout(resolve, 40));
  expect(manager.getState().activePath).toBe("fallback");
  expect(fetchCalls).toBeGreaterThanOrEqual(2);
  expect(sleeps.some((delay) => delay >= 1000)).toBe(true);
});

test("test_stop_flushes_remaining_and_resolves", async () => {
  stubWebSocket();
  const { config, store } = makeConfig();
  await store.init("s1");
  for (let seq = 0; seq < 3; seq++) await store.appendChunk(frame(seq));
  wsBehavior = (ws) => ws.open();
  const manager = makeManager(config);
  await manager.start();
  const ws = FakeWebSocket.instances[0];
  if (ws === undefined) throw new Error("no websocket instance");
  await until(() => ws.sent.length >= 3);
  await manager.stop();
  expect(await store.getUnackedChunks()).toHaveLength(3);
});

test("test_interleaved_chunks_from_both_paths_safe", async () => {
  stubWebSocket();
  const { config, store } = makeConfig({ fallbackFailureThreshold: 1 });
  await store.init("s1");
  await store.appendChunk(frame(0));
  await store.appendChunk(frame(1));

  wsBehavior = (ws) => ws.open();
  let fetchCalls = 0;
  stubFetch(async () => {
    fetchCalls += 1;
    return jsonResponse(200, { ack: true, watermark: 2 });
  });

  const manager = makeManager(config);
  await manager.start();
  const ws = FakeWebSocket.instances[0];
  if (ws === undefined) throw new Error("no websocket instance");
  await until(() => ws.sent.length >= 2);

  ws.message(JSON.stringify({ type: "ack", watermark: 1 }));
  await until(async () => (await store.getState()).highestAckedSequence === 0);

  ws.fail();
  await until(() => manager.getState().activePath === "fallback");
  await until(async () => (await store.getState()).pendingChunks.length === 0);

  expect(fetchCalls).toBeGreaterThanOrEqual(1);
  expect((await store.getState()).highestAckedSequence).toBe(1);
});

test("test_reconnect_backoff_resets_on_success", async () => {
  stubWebSocket();
  const sleeps: number[] = [];
  let attempt = 0;
  wsBehavior = (ws) => {
    attempt += 1;
    if (attempt === 1) ws.fail();
    else ws.open();
  };
  const path = new PrimaryPath(
    "ws://primary.test",
    "s1",
    "token-1",
    () => {},
    () => {},
    { sleep: recordingSleep(sleeps) },
  );
  await path.connect();
  await until(() => attempt >= 2);
  expect(sleeps).toEqual([1000]);

  const ws = FakeWebSocket.instances[FakeWebSocket.instances.length - 1];
  if (ws === undefined) throw new Error("no websocket instance");
  ws.fail();
  await until(() => sleeps.length >= 2);
  expect(sleeps[1]).toBe(1000);
  path.disconnect();
});

test("primary connection attempt settles when the websocket never opens or closes", async () => {
  stubWebSocket();
  wsBehavior = () => {};
  const errors: string[] = [];
  let connected = false;
  const path = new PrimaryPath(
    "ws://primary.test",
    "s1",
    "token-1",
    () => {
      connected = true;
    },
    (error) => errors.push(error.message),
    { connectTimeoutMs: 10 },
  );
  const started = Date.now();
  await path.connect();
  expect(Date.now() - started).toBeLessThan(500);
  expect(connected).toBe(false);
  expect(errors.some((message) => message.includes("timed out"))).toBe(true);
  path.disconnect();
});

test("test_auth_expiry_triggers_refresh", async () => {
  stubWebSocket();
  let refreshed = false;
  const { config } = makeConfig({
    refreshAccessToken: async () => {
      refreshed = true;
      return "token-2";
    },
  });
  wsBehavior = (ws) => {
    ws.open();
    ws.message(JSON.stringify({ type: "error", code: "auth_expired" }));
  };
  const manager = makeManager(config);
  await manager.start();
  await until(() =>
    FakeWebSocket.instances.some((ws) =>
      ws.sent.some(
        (data) => typeof data === "string" && data.includes("Bearer token-2"),
      ),
    ),
  );
  expect(refreshed).toBe(true);
  const last = FakeWebSocket.instances.find((ws) =>
    ws.sent.some((data) => typeof data === "string" && data.includes("Bearer token-2")),
  );
  expect(last?.url).not.toContain("ticket=");
  manager.abort();
});
