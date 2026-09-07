/**
 * Main-thread OPFS chunk store: interface, backends, and factory.
 *
 * # On-disk layout contract (OPFS worker backend — see opfs-worker.ts)
 *
 * ```
 * {OPFS root}/sap-sessions/{sessionId}/
 *   chunks.bin   — append-only log of FULL frames (9-byte header + payload)
 *   state.json   — { "highestAckedSequence": number,
 *                    "deliveryPath": "primary"|"fallback",
 *                    "pendingChunks": [{ seq, offset, length }] }
 * ```
 *
 * `pendingChunks[].offset` is the byte offset of the frame inside `chunks.bin`;
 * `length` is the full frame length. `chunks.bin` is never truncated — pruning
 * only updates `state.json`. Task 4 (service worker) and Task 3 (delivery)
 * rely on this layout.
 */

import type { DeliveryPath } from "./types";
import type { WorkerRequestNoId, WorkerResponse } from "./opfs-worker";
import { createIndexedDbStore } from "./idb-store";

/** Location of one pending chunk within the session's chunk log. */
export interface PendingChunk {
  /** Frame sequence index (first 4 bytes of the frame header). */
  seq: number;
  /** Byte offset of the frame inside `chunks.bin`. */
  offset: number;
  /** Full frame length in bytes (header + payload). */
  length: number;
}

/** Durable state persisted per session as `state.json`. */
export interface StoreState {
  /** Highest sequence index acked by the server (watermark - 1). */
  highestAckedSequence: number;
  /** Delivery path that was last active. */
  deliveryPath: DeliveryPath;
  /** Chunks written to the log but not yet acked. */
  pendingChunks: PendingChunk[];
}

/**
 * Durable per-session chunk store.
 *
 * # Watermark semantics (server-side convention)
 *
 * A server ack `watermark: N` means "chunks with sequence index 0..N-1 are
 * durably written". Therefore:
 *
 * - a chunk with seq `s` is UNACKED iff `s >= watermark`, equivalently
 *   `s > highestAckedSequence` where `highestAckedSequence = watermark - 1`;
 * - `pruneChunks(watermark)` sets `highestAckedSequence = watermark - 1` and
 *   removes pending chunks with `seq < watermark`;
 * - `getUnackedChunks()` reads `highestAckedSequence` from stored state and
 *   returns pending chunks with `seq > highestAckedSequence`;
 * - the initial value of `highestAckedSequence` is -1 (nothing acked).
 */
export interface OPFSStore {
  /** Open (or re-open) the session, restoring persisted state if present. */
  init(sessionId: string): Promise<void>;
  /** Append a full frame (9-byte header + payload) to the chunk log. */
  appendChunk(frame: ArrayBuffer): Promise<void>;
  /** Return framed bytes for every pending chunk with `seq > highestAckedSequence`. */
  getUnackedChunks(): Promise<ArrayBuffer[]>;
  /** Mark chunks with `seq < watermark` as acked and drop them from pending. */
  pruneChunks(watermark: number): Promise<void>;
  /** Return a copy of the persisted store state. */
  getState(): Promise<StoreState>;
  /** Merge a partial state (e.g. deliveryPath) and persist. */
  updateState(partial: Partial<StoreState>): Promise<void>;
  /** Remove all persisted data for the current session. */
  deleteSession(): Promise<void>;
}

/** Initial store state: nothing acked, primary path, no pending chunks. */
export function createInitialStoreState(): StoreState {
  return { highestAckedSequence: -1, deliveryPath: "primary", pendingChunks: [] };
}

/** Deep-copy a store state (pendingChunks entries are copied too). */
export function cloneStoreState(state: StoreState): StoreState {
  return {
    highestAckedSequence: state.highestAckedSequence,
    deliveryPath: state.deliveryPath,
    pendingChunks: state.pendingChunks.map((p) => ({ seq: p.seq, offset: p.offset, length: p.length })),
  };
}

/** Runtime type guard for values parsed from `state.json` or message boundaries. */
export function isStoreState(value: unknown): value is StoreState {
  if (typeof value !== "object" || value === null) return false;
  const record = value as Record<string, unknown>;
  if (typeof record.highestAckedSequence !== "number") return false;
  if (record.deliveryPath !== "primary" && record.deliveryPath !== "fallback") return false;
  if (!Array.isArray(record.pendingChunks)) return false;
  return record.pendingChunks.every(isPendingChunk);
}

function isPendingChunk(value: unknown): value is PendingChunk {
  if (typeof value !== "object" || value === null) return false;
  const record = value as Record<string, unknown>;
  return (
    typeof record.seq === "number" &&
    typeof record.offset === "number" &&
    typeof record.length === "number"
  );
}

/** Per-session in-memory data for {@link MemoryStore}. */
interface MemorySession {
  state: StoreState;
  /** seq -> full frame bytes. */
  frames: Map<number, ArrayBuffer>;
}

/**
 * In-memory `OPFSStore` implementation. Used by test runtimes (bun/node)
 * and as a last-resort backend; no durability across process restarts.
 */
export class MemoryStore implements OPFSStore {
  private readonly sessions = new Map<string, MemorySession>();
  private sessionId: string | null = null;

  public async init(sessionId: string): Promise<void> {
    this.sessionId = sessionId;
    if (!this.sessions.has(sessionId)) {
      this.sessions.set(sessionId, { state: createInitialStoreState(), frames: new Map() });
    }
  }

  public async appendChunk(frame: ArrayBuffer): Promise<void> {
    const session = this.requireSession();
    const seq = new DataView(frame).getUint32(0);
    session.frames.set(seq, frame);
    session.state.pendingChunks.push({ seq, offset: 0, length: frame.byteLength });
  }

  public async getUnackedChunks(): Promise<ArrayBuffer[]> {
    const session = this.requireSession();
    const result: ArrayBuffer[] = [];
    for (const pending of session.state.pendingChunks) {
      if (pending.seq <= session.state.highestAckedSequence) continue;
      const frame = session.frames.get(pending.seq);
      if (frame === undefined) {
        throw new Error(`frame for seq ${pending.seq} missing from store`);
      }
      result.push(frame);
    }
    return result;
  }

  public async pruneChunks(watermark: number): Promise<void> {
    const session = this.requireSession();
    session.state.highestAckedSequence = watermark - 1;
    for (const pending of session.state.pendingChunks) {
      if (pending.seq < watermark) session.frames.delete(pending.seq);
    }
    session.state.pendingChunks = session.state.pendingChunks.filter((p) => p.seq >= watermark);
  }

  public async getState(): Promise<StoreState> {
    return cloneStoreState(this.requireSession().state);
  }

  public async updateState(partial: Partial<StoreState>): Promise<void> {
    const session = this.requireSession();
    session.state = { ...session.state, ...partial };
  }

  public async deleteSession(): Promise<void> {
    if (this.sessionId !== null) {
      this.sessions.delete(this.sessionId);
      this.sessionId = null;
    }
  }

  private requireSession(): MemorySession {
    if (this.sessionId === null) {
      throw new Error("store not initialized: call init() first");
    }
    const session = this.sessions.get(this.sessionId);
    if (session === undefined) {
      throw new Error(`no session data for ${this.sessionId}`);
    }
    return session;
  }
}

interface PendingRequest {
  resolve: (value: unknown) => void;
  reject: (reason: Error) => void;
}

/**
 * `OPFSStore` backed by a dedicated Web Worker running
 * `FileSystemSyncAccessHandle` operations (see opfs-worker.ts).
 */
export class OpfsWorkerStore implements OPFSStore {
  private readonly worker: Worker;
  private readonly pending = new Map<number, PendingRequest>();
  private nextId = 1;

  /**
   * @param workerUrl URL of the worker script (module worker).
   */
  public constructor(workerUrl: string | URL) {
    this.worker = new Worker(workerUrl, { type: "module" });
    this.worker.onmessage = (event: MessageEvent) => {
      this.handleResponse(event.data);
    };
    this.worker.onerror = (event) => {
      this.rejectAll(new Error(event.message));
    };
  }

  public init(sessionId: string): Promise<void> {
    return this.request({ type: "init", sessionId }).then(() => undefined);
  }

  public appendChunk(frame: ArrayBuffer): Promise<void> {
    return this.request({ type: "appendChunk", frame }).then(() => undefined);
  }

  public async getUnackedChunks(): Promise<ArrayBuffer[]> {
    const result = await this.request({ type: "getUnackedChunks" });
    if (Array.isArray(result) && result.every((item) => item instanceof ArrayBuffer)) {
      return result;
    }
    throw new Error("worker returned invalid chunk list");
  }

  public pruneChunks(watermark: number): Promise<void> {
    return this.request({ type: "pruneChunks", watermark }).then(() => undefined);
  }

  public async getState(): Promise<StoreState> {
    const result = await this.request({ type: "getState" });
    if (!isStoreState(result)) {
      throw new Error("worker returned invalid store state");
    }
    return result;
  }

  public updateState(partial: Partial<StoreState>): Promise<void> {
    return this.request({ type: "updateState", partial }).then(() => undefined);
  }

  public deleteSession(): Promise<void> {
    return this.request({ type: "deleteSession" }).then(() => undefined);
  }

  /** Reject in-flight requests and terminate the worker. */
  public dispose(): void {
    this.rejectAll(new Error("OPFS worker disposed"));
    this.worker.terminate();
  }

  private request(req: WorkerRequestNoId): Promise<unknown> {
    const id = this.nextId;
    this.nextId += 1;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.worker.postMessage({ id, ...req });
    });
  }

  private handleResponse(data: unknown): void {
    if (!isWorkerResponse(data)) return;
    const entry = this.pending.get(data.id);
    if (entry === undefined) return;
    this.pending.delete(data.id);
    if (data.ok) {
      entry.resolve(data.result);
    } else {
      entry.reject(new Error(data.error));
    }
  }

  private rejectAll(reason: Error): void {
    for (const entry of this.pending.values()) entry.reject(reason);
    this.pending.clear();
  }
}

function isWorkerResponse(value: unknown): value is WorkerResponse {
  if (typeof value !== "object" || value === null) return false;
  const record = value as Record<string, unknown>;
  if (typeof record.id !== "number") return false;
  if (typeof record.ok !== "boolean") return false;
  if (record.ok) return true;
  return typeof record.error === "string";
}

/**
 * Create the best available `OPFSStore` backend for this environment.
 *
 * - Chromium (`FileSystemSyncAccessHandle` + `Worker` available): a dedicated
 *   worker backed by OPFS SyncAccessHandle writes — tab-crash durable.
 * - Browsers with IndexedDB (Firefox, Safari): IndexedDB-backed store —
 *   survives browser restarts, not tab-crash durable.
 * - Everything else (bun/node test runtimes): in-memory store.
 *
 * Never throws: feature detection is guarded so the module imports cleanly in
 * every environment.
 */
export function createStorage(): OPFSStore {
  if (typeof FileSystemSyncAccessHandle !== "undefined" && typeof Worker !== "undefined") {
    return new OpfsWorkerStore(new URL("./opfs-worker.ts", import.meta.url));
  }
  if (typeof indexedDB !== "undefined") {
    return createIndexedDbStore();
  }
  return new MemoryStore();
}
