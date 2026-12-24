import { afterEach, beforeEach, expect, test } from "bun:test";
import { ReliableAudioRecorder } from "../src/index";
import { MemoryStore } from "../src/opfs-store";
import type { ReliableAudioRecorderConfig, DeliveryPath } from "../src/types";
import type { DeliveryError } from "../src/types";

class FakeMediaStream {}

class FakeMediaRecorder {
  public static readonly instances: FakeMediaRecorder[] = [];

  public static isTypeSupported(_mimeType: string): boolean {
    return true;
  }

  public ondataavailable: ((event: { data: Blob }) => void) | null = null;
  public onstart: (() => void) | null = null;
  public onstop: (() => void) | null = null;
  public onerror: (() => void) | null = null;

  public state: "inactive" | "recording" | "paused" = "inactive";
  public mimeType = "audio/webm;codecs=opus";
  public startTimeslice: number | undefined;
  public pauseCalls = 0;
  public resumeCalls = 0;

  public constructor() {
    FakeMediaRecorder.instances.push(this);
  }

  public start(timeslice?: number): void {
    this.startTimeslice = timeslice;
    this.state = "recording";
    this.onstart?.();
  }

  public pause(): void {
    this.pauseCalls += 1;
    this.state = "paused";
  }

  public resume(): void {
    this.resumeCalls += 1;
    this.state = "recording";
  }

  public stop(): void {
    this.state = "inactive";
    this.onstop?.();
  }

  public emit(blob: Blob): void {
    this.ondataavailable?.({ data: blob });
  }
}

type WsBehavior = (ws: FakeWebSocket) => void;

class FakeWebSocket {
  public static readonly instances: FakeWebSocket[] = [];

  public readyState = 0;
  public readonly url: string;
  public readonly sent: ArrayBuffer[] = [];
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

  public send(data: ArrayBuffer): void {
    this.sent.push(data);
  }

  public close(): void {
    this.readyState = 3;
  }

  public open(): void {
    this.readyState = 1;
    this.onopen?.({});
  }

  public fail(code = 1006): void {
    this.readyState = 3;
    this.onerror?.({});
    this.onclose?.({ code } as CloseEvent);
  }

  public message(data: unknown): void {
    this.onmessage?.({ data } as MessageEvent);
  }
}

const defaultWsBehavior: WsBehavior = (ws) => ws.open();
let wsBehavior: WsBehavior = defaultWsBehavior;

function lastRecorder(): FakeMediaRecorder {
  const last = FakeMediaRecorder.instances.at(-1);
  if (last === undefined) throw new Error("no MediaRecorder instance");
  return last;
}

function lastWebSocket(): FakeWebSocket {
  const last = FakeWebSocket.instances.at(-1);
  if (last === undefined) throw new Error("no WebSocket instance");
  return last;
}

function stubWebSocket(): void {
  Object.defineProperty(globalThis, "WebSocket", { value: FakeWebSocket, configurable: true, writable: true });
}

function stubMediaRecorder(): void {
  Object.defineProperty(globalThis, "MediaRecorder", { value: FakeMediaRecorder, configurable: true, writable: true });
}

function stubMediaDevices(): void {
  const getUserMedia = async (): Promise<MediaStream> => new FakeMediaStream() as MediaStream;
  Object.defineProperty(navigator, "mediaDevices", { value: { getUserMedia }, configurable: true, writable: true });
}

function stubFetch(impl: typeof fetch): void {
  const wrapped = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/v1/live-tickets")) {
      return new Response(JSON.stringify({ ticket: "test-ticket" }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    }
    return impl(input, init);
  }) as typeof fetch;
  Object.defineProperty(globalThis, "fetch", { value: wrapped, configurable: true, writable: true });
}

async function until(predicate: () => boolean | Promise<boolean>, timeoutMs = 2000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!(await predicate())) {
    if (Date.now() > deadline) throw new Error("condition not met within timeout");
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}

function makeConfig(overrides: Partial<ReliableAudioRecorderConfig> = {}): ReliableAudioRecorderConfig {
  return {
    sessionId: "s1",
    accessToken: "token-1",
    refreshToken: "refresh-1",
    primaryUrl: "ws://primary.test",
    fallbackUrl: "https://fallback.test",
    deliveryManagerOptions: { stopFlushDeadlineMs: 50 },
    ...overrides,
  };
}

const recorders: ReliableAudioRecorder[] = [];

function makeRecorder(config: ReliableAudioRecorderConfig): ReliableAudioRecorder {
  const recorder = new ReliableAudioRecorder(config);
  recorders.push(recorder);
  return recorder;
}

const originalWebSocket = globalThis.WebSocket;
const originalMediaRecorder = (globalThis as { MediaRecorder?: unknown }).MediaRecorder;
const originalFetch = globalThis.fetch;

beforeEach(() => {
  wsBehavior = defaultWsBehavior;
  FakeWebSocket.instances.length = 0;
  FakeMediaRecorder.instances.length = 0;
  stubWebSocket();
  stubMediaRecorder();
  stubFetch(async () => new Response(null, { status: 500 }));
  stubMediaDevices();
});

afterEach(async () => {
  while (recorders.length > 0) {
    const recorder = recorders.pop();
    recorder?.destroy();
  }
  Object.defineProperty(globalThis, "WebSocket", { value: originalWebSocket, configurable: true, writable: true });
  if (originalMediaRecorder === undefined) {
    Reflect.deleteProperty(globalThis, "MediaRecorder");
  } else {
    Object.defineProperty(globalThis, "MediaRecorder", { value: originalMediaRecorder, configurable: true, writable: true });
  }
  Object.defineProperty(globalThis, "fetch", { value: originalFetch, configurable: true, writable: true });
});

test("test_start_stop_lifecycle", async () => {
  const recorder = makeRecorder(makeConfig());
  await recorder.start();
  expect(recorder.getState().capturing).toBe(true);

  await recorder.stop();
  expect(recorder.getState().capturing).toBe(false);
});

test("test_pause_resume", async () => {
  const recorder = makeRecorder(makeConfig());
  await recorder.start();

  recorder.pause();
  expect(lastRecorder().pauseCalls).toBe(1);
  expect(lastRecorder().state).toBe("paused");

  recorder.resume();
  expect(lastRecorder().resumeCalls).toBe(1);
  expect(lastRecorder().state).toBe("recording");
});

test("test_chunks_queued_on_capture", async () => {
  const queued: number[] = [];
  const recorder = makeRecorder(makeConfig({ onChunkQueued: (seq) => queued.push(seq) }));
  await recorder.start();

  lastRecorder().emit(new Blob([new Uint8Array([1, 2, 3])]));
  await until(() => queued.length >= 1);

  expect(queued).toEqual([0]);
});

test("test_on_sync_complete_fires_when_all_acked", async () => {
  const synced: number[] = [];
  const store = new MemoryStore();
  await store.init("s1");
  const recorder = makeRecorder(makeConfig({ onSyncComplete: () => synced.push(1), opfsStore: store }));
  await recorder.start();

  lastRecorder().emit(new Blob([new Uint8Array([1])]));
  const ws = lastWebSocket();
  await until(() => ws.sent.length >= 1);
  ws.message(JSON.stringify({ type: "ack", watermark: 1 }));

  const stopPromise = recorder.stop();
  await until(() => ws.sent.length >= 2);
  ws.message(JSON.stringify({ type: "ack", watermark: 2 }));
  await stopPromise;

  await until(() => synced.length >= 1);
  expect(synced).toEqual([1]);
  await expect(store.getUnackedChunks()).rejects.toThrow(/not initialized/);
});

test("test_on_path_changed_fires_on_switchover", async () => {
  stubFetch(async () => {
    throw new Error("down");
  });
  const pathChanges: DeliveryPath[] = [];
  const recorder = makeRecorder(
    makeConfig({
      fallbackFailureThreshold: 1,
      primaryRecoveryIntervalMs: 15,
      onPathChanged: (path) => pathChanges.push(path),
    }),
  );
  let attempt = 0;
  wsBehavior = (ws) => {
    attempt += 1;
    if (attempt <= 2) ws.fail();
    else ws.open();
  };

  await recorder.start();
  await until(() => pathChanges.includes("fallback"));
  await until(() => pathChanges.includes("primary"), 3000);

  expect(pathChanges).toEqual(["fallback", "primary"]);
});

test("test_get_state_returns_accurate_snapshot", async () => {
  const recorder = makeRecorder(makeConfig());
  await recorder.start();

  lastRecorder().emit(new Blob([new Uint8Array([1])]));
  lastRecorder().emit(new Blob([new Uint8Array([2])]));
  const ws = lastWebSocket();
  await until(() => ws.sent.length >= 2);
  ws.message(JSON.stringify({ type: "ack", watermark: 1 }));
  await until(() => recorder.getState().pendingChunkCount === 1);

  const state = recorder.getState();
  expect(state.capturing).toBe(true);
  expect(state.deliveryPath).toBe("primary");
  expect(state.highestAckedSequence).toBe(0);
  expect(state.totalChunksCaptured).toBe(2);
  expect(state.totalChunksAcked).toBe(1);
  expect(state.pendingChunkCount).toBe(1);
});

test("test_destroy_preserves_opfs_data", async () => {
  const store = new MemoryStore();
  await store.init("s1");
  const recorder = makeRecorder(makeConfig({ opfsStore: store }));
  await recorder.start();

  lastRecorder().emit(new Blob([new Uint8Array([1])]));
  await until(() => lastWebSocket().sent.length >= 1);

  recorder.destroy();
  recorders.splice(recorders.indexOf(recorder), 1);

  expect(await store.getUnackedChunks()).toHaveLength(1);
});

test("test_stop_resolves_before_sync_complete", async () => {
  const synced: number[] = [];
  const recorder = makeRecorder(makeConfig({ onSyncComplete: () => synced.push(1) }));
  await recorder.start();

  lastRecorder().emit(new Blob([new Uint8Array([1])]));
  const ws = lastWebSocket();
  await until(() => ws.sent.length >= 1);

  await recorder.stop();
  expect(synced).toHaveLength(0);

  ws.message(JSON.stringify({ type: "ack", watermark: 2 }));
  await until(() => synced.length >= 1);
});

test("test_error_callback_on_auth_failure", async () => {
  stubFetch(async () => {
    throw new Error("network down");
  });
  const errors: DeliveryError[] = [];
  const recorder = makeRecorder(makeConfig({ onError: (error) => errors.push(error) }));
  wsBehavior = (ws) => {
    ws.open();
    ws.message(JSON.stringify({ type: "error", code: "auth_expired" }));
  };

  await recorder.start();
  await until(() => errors.length >= 1);

  expect(errors[0]?.code).toBe("auth_expired");
  expect(errors[0]?.path).toBe("primary");
});
