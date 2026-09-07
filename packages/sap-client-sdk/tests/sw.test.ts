import { describe, expect, mock, test } from "bun:test";
import { decodeFrame, encodeFrame, FRAME_AUDIO } from "../src/framing";
import { MemoryStore, type OPFSStore, type StoreState } from "../src/opfs-store";
import { bindServiceWorkerLifecycle, flushUnackedChunks, type FlushDeps, type SessionData } from "../src/sw";
import { registerServiceWorker } from "../src/sw-register";

/** Encode a text payload into a frame with the given sequence index. */
function frameFor(seq: number, text: string): ArrayBuffer {
  return encodeFrame(seq, new TextEncoder().encode(text).buffer, FRAME_AUDIO);
}

/** `OPFSStore` decorator that records prune watermarks and delete snapshots. */
class TrackingStore implements OPFSStore {
  public readonly pruneWatermarks: number[] = [];
  public deleteCalls = 0;
  public snapshotAtDelete: StoreState | null = null;

  public constructor(private readonly inner: OPFSStore) {}

  public async init(sessionId: string): Promise<void> {
    await this.inner.init(sessionId);
  }
  public async appendChunk(frame: ArrayBuffer): Promise<void> {
    await this.inner.appendChunk(frame);
  }
  public async getUnackedChunks(): Promise<ArrayBuffer[]> {
    return this.inner.getUnackedChunks();
  }
  public async pruneChunks(watermark: number): Promise<void> {
    this.pruneWatermarks.push(watermark);
    await this.inner.pruneChunks(watermark);
  }
  public async getState(): Promise<StoreState> {
    return this.inner.getState();
  }
  public async updateState(partial: Partial<StoreState>): Promise<void> {
    await this.inner.updateState(partial);
  }
  public async deleteSession(): Promise<void> {
    this.snapshotAtDelete = await this.inner.getState();
    this.deleteCalls += 1;
    await this.inner.deleteSession();
  }
}

/** Build `FlushDeps` around a single session with an injected postChunk. */
function depsFor(session: SessionData, postChunk: FlushDeps["postChunk"]): FlushDeps {
  return {
    listSessions: async () => [session],
    postChunk,
  };
}

/** Replace `globalThis.navigator` with a fake for the duration of `fn`. */
async function withNavigator<T>(fake: object, fn: () => Promise<T>): Promise<T> {
  const original = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  Object.defineProperty(globalThis, "navigator", { value: fake, configurable: true, writable: true });
  try {
    return await fn();
  } finally {
    if (original !== undefined) {
      Object.defineProperty(globalThis, "navigator", original);
    } else {
      delete (globalThis as { navigator?: unknown }).navigator;
    }
  }
}

/** Replace a global property with a fake for the duration of `fn`. */
async function withGlobal<T>(key: string, fake: unknown, fn: () => Promise<T>): Promise<T> {
  const original = Object.getOwnPropertyDescriptor(globalThis, key);
  Object.defineProperty(globalThis, key, { value: fake, configurable: true, writable: true });
  try {
    return await fn();
  } finally {
    if (original !== undefined) {
      Object.defineProperty(globalThis, key, original);
    } else {
      delete (globalThis as Record<string, unknown>)[key];
    }
  }
}

/** Capture `globalThis.addEventListener` registrations for the duration of `fn`. */
async function withGlobalEventCapture(fn: (listeners: Map<string, Array<() => void>>) => Promise<void>): Promise<void> {
  const listeners = new Map<string, Array<() => void>>();
  await withGlobal(
    "addEventListener",
    (type: string, handler: () => void) => {
      const list = listeners.get(type) ?? [];
      list.push(handler);
      listeners.set(type, list);
    },
    () => fn(listeners),
  );
}

describe("service worker registration", () => {
  test("registers background sync on chromium", async () => {
    const syncRegister = mock(async (_tag: string): Promise<void> => {});
    const register = mock(async (_scriptURL: string, _options?: RegistrationOptions) => ({
      active: { state: "activated" },
      installing: null,
      waiting: null,
      sync: { register: syncRegister },
    }));
    await withNavigator({ serviceWorker: { register, getRegistrations: mock(async () => []) } }, async () => {
      const registration = await registerServiceWorker("/sw.js");
      expect(registration).not.toBeNull();
      expect(register).toHaveBeenCalledWith("/sw.js", { scope: "/" });
      expect(syncRegister).toHaveBeenCalledTimes(1);
      expect(syncRegister).toHaveBeenCalledWith("sap-delivery");
    });
  });

  test("falls back to message-based flush when background sync is unsupported", async () => {
    const postMessage = mock((_message: unknown): void => {});
    const register = mock(async () => ({
      active: { postMessage, state: "activated" },
      installing: null,
      waiting: null,
      // NOTE: no `sync` property — Firefox/Safari registration shape.
    }));
    const docListeners = new Map<string, Array<() => void>>();
    const fakeDocument = {
      visibilityState: "visible",
      addEventListener: (type: string, handler: () => void) => {
        const list = docListeners.get(type) ?? [];
        list.push(handler);
        docListeners.set(type, list);
      },
    };
    const nav = { serviceWorker: { register, controller: null } };
    await withNavigator(nav, () =>
      withGlobal("document", fakeDocument, () =>
        withGlobalEventCapture(async (listeners) => {
          const registration = await registerServiceWorker("/sw.js");
          expect(registration).not.toBeNull();
          expect(listeners.has("load")).toBe(true);
          expect(listeners.has("online")).toBe(true);
          expect(docListeners.has("visibilitychange")).toBe(true);

          for (const handler of listeners.get("load") ?? []) handler();
          for (const handler of listeners.get("online") ?? []) handler();
          for (const handler of docListeners.get("visibilitychange") ?? []) handler();

          expect(postMessage).toHaveBeenCalledTimes(3);
          for (const call of postMessage.mock.calls) {
            expect(call[0]).toEqual({ type: "sap-flush" });
          }
        }),
      ),
    );
  });
});

describe("flushUnackedChunks", () => {
  test("delivers all unacked chunks, prunes, and deletes the session", async () => {
    const inner = new MemoryStore();
    await inner.init("s1");
    await inner.appendChunk(frameFor(0, "a"));
    await inner.appendChunk(frameFor(1, "b"));
    await inner.appendChunk(frameFor(2, "c"));
    const store = new TrackingStore(inner);

    const postedSeqs: number[] = [];
    const postChunk = mock(async (_url: string, _sessionId: string, _token: string, frame: ArrayBuffer) => {
      postedSeqs.push(decodeFrame(frame).sequenceIndex);
      return decodeFrame(frame).sequenceIndex + 1;
    });
    const session: SessionData = {
      sessionId: "s1",
      accessToken: "tok",
      fallbackUrl: "https://fallback.example.com",
      store,
    };

    const result = await flushUnackedChunks(depsFor(session, postChunk));

    expect(result.delivered).toBe(3);
    expect(result.remaining).toBe(0);
    expect(postChunk).toHaveBeenCalledTimes(3);
    expect(postedSeqs).toEqual([0, 1, 2]);
    expect(store.pruneWatermarks).toEqual([1, 2, 3]);
    expect(store.deleteCalls).toBe(1);
    expect(store.snapshotAtDelete?.highestAckedSequence).toBe(2);
  });

  test("partial failure keeps the remaining chunks in the store", async () => {
    const inner = new MemoryStore();
    await inner.init("s1");
    await inner.appendChunk(frameFor(0, "a"));
    await inner.appendChunk(frameFor(1, "b"));
    await inner.appendChunk(frameFor(2, "c"));
    const store = new TrackingStore(inner);

    const postChunk = mock(async (_url: string, _sessionId: string, _token: string, frame: ArrayBuffer) => {
      const seq = decodeFrame(frame).sequenceIndex;
      if (seq === 1) throw new Error("network down");
      return seq + 1;
    });
    const session: SessionData = {
      sessionId: "s1",
      accessToken: "tok",
      fallbackUrl: "https://fallback.example.com",
      store,
    };

    const result = await flushUnackedChunks(depsFor(session, postChunk));

    expect(result.delivered).toBe(1);
    expect(result.remaining).toBe(2);
    expect(store.pruneWatermarks).toEqual([1]);
    expect(store.deleteCalls).toBe(0);
    const unacked = await store.getUnackedChunks();
    expect(unacked.map((f) => decodeFrame(f).sequenceIndex)).toEqual([1, 2]);
  });

  test("flush completing a session deletes its directory", async () => {
    const inner = new MemoryStore();
    await inner.init("s1");
    await inner.appendChunk(frameFor(0, "x"));
    await inner.appendChunk(frameFor(1, "y"));
    const store = new TrackingStore(inner);

    const postChunk = mock(async (_url: string, _sessionId: string, _token: string, frame: ArrayBuffer) => {
      return decodeFrame(frame).sequenceIndex + 1;
    });
    const session: SessionData = {
      sessionId: "s1",
      accessToken: "tok",
      fallbackUrl: "https://fallback.example.com",
      store,
    };

    const result = await flushUnackedChunks(depsFor(session, postChunk));

    expect(result.delivered).toBe(2);
    expect(result.remaining).toBe(0);
    expect(store.deleteCalls).toBe(1);
    expect(store.snapshotAtDelete?.pendingChunks).toEqual([]);
    expect(store.snapshotAtDelete?.highestAckedSequence).toBe(1);
    // The store has no session data left after deletion.
    await expect(inner.getUnackedChunks()).rejects.toThrow(/not initialized/);
    await inner.init("s1");
    expect(await inner.getUnackedChunks()).toEqual([]);
  });
});

describe("service worker lifecycle", () => {
  test("install and activate invoke skipWaiting and clients.claim", () => {
    const handlers = new Map<string, (event: ExtendableEvent) => void>();
    const waits: unknown[] = [];
    const skipWaiting = mock(async (): Promise<void> => {});
    const claim = mock(async (): Promise<void> => {});
    const scope = {
      addEventListener: (type: string, handler: (event: ExtendableEvent) => void) => handlers.set(type, handler),
      skipWaiting,
      clients: { claim },
    } as unknown as ServiceWorkerGlobalScope;

    bindServiceWorkerLifecycle(scope);

    expect(handlers.has("install")).toBe(true);
    expect(handlers.has("activate")).toBe(true);
    expect(handlers.has("sync")).toBe(true);
    expect(handlers.has("message")).toBe(true);

    const waitUntil = (promise: unknown): void => {
      waits.push(promise);
    };
    handlers.get("install")?.({ waitUntil } as unknown as ExtendableEvent);
    expect(skipWaiting).toHaveBeenCalledTimes(1);
    expect(waits).toHaveLength(1);

    handlers.get("activate")?.({ waitUntil } as unknown as ExtendableEvent);
    expect(claim).toHaveBeenCalledTimes(1);
    expect(waits).toHaveLength(2);
  });
});
