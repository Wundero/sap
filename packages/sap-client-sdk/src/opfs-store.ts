/**
 * Main-thread OPFS chunk store: interface, backends, and factory.
 *
 * # On-disk layout contract (OPFS worker backend — see opfs-worker.ts)
 *
 * ```
 * {OPFS root}/sap-sessions/{sessionId}/
 *   chunks.bin   — append-only log of FULL frames (9-byte V1 header, or
 *                  10-byte V2 header when the frame carries a channel byte)
 *   state.json   — { "highestAckedSequence": number,
 *                    "deliveryPath": "primary"|"fallback",
 *                    "highestAckedByChannel"?: { [channel: string]: number },
 *                    "pendingChunks": [{ seq, offset, length,
 *                                        key?, channel? }] }
 * ```
 *
 * `pendingChunks[].offset` is the byte offset of the frame inside `chunks.bin`;
 * `length` is the full frame length. `chunks.bin` is never truncated — pruning
 * only updates `state.json`. Task 4 (service worker) and Task 3 (delivery)
 * rely on this layout.
 *
 * Multi-channel sessions key durable frames on a composite
 * `key = channelIndex * 2^32 + sequenceIndex` (see {@link frameKey}) so
 * channels never collide while each frame keeps its per-channel sequence.
 * Channel 0 / V1 frames reduce to the plain `sequenceIndex` key.
 */

import type { DeliveryPath } from "./types";
import type { WorkerRequestNoId, WorkerResponse } from "./opfs-worker";
import { createIndexedDbStore } from "./idb-store";

/** Location of one pending chunk within the session's chunk log. */
export interface PendingChunk {
  /** Frame sequence index (first 4 bytes of the frame header), per channel. */
  seq: number;
  /** Byte offset of the frame inside `chunks.bin`. */
  offset: number;
  /** Full frame length in bytes (header + payload). */
  length: number;
  /**
   * Globally unique durability key: `channelIndex * 2^32 + seq`
   * ({@link frameKey}). Absent (or equal to `seq`) for channel-0/V1 frames.
   */
  key?: number;
  /** Capture channel index. Absent means 0 (V1 frame). */
  channel?: number;
}

/** Durable state persisted per session as `state.json`. */
export interface StoreState {
  /** Highest sequence index acked by the server for channel 0 (watermark - 1). */
  highestAckedSequence: number;
  /** Delivery path that was last active. */
  deliveryPath: DeliveryPath;
  /** Chunks written to the log but not yet acked. */
  pendingChunks: PendingChunk[];
  /**
   * Highest acked sequence per channel > 0 (watermark - 1), keyed by the
   * decimal channel index. Channel 0 lives in {@link highestAckedSequence}.
   */
  highestAckedByChannel?: Record<string, number>;
}

/**
 * Composite durability key: `channelIndex * 4294967296 + sequenceIndex`.
 *
 * Globally unique across channels while the frame keeps its per-channel
 * sequence. Safe as an exact JS number: max (255 * 2^32 + 2^32 - 1) ≈ 1.1e12,
 * well below 2^53. For channel 0 this reduces to `sequenceIndex`.
 */
export function frameKey(channelIndex: number, sequenceIndex: number): number {
  return channelIndex * 4294967296 + sequenceIndex;
}

/** Channel index of a pending chunk (0 for V1 entries without a channel field). */
export function pendingChannel(pending: PendingChunk): number {
  return pending.channel ?? 0;
}

/** Map key under which a pending chunk's frame bytes are stored. */
export function pendingKey(pending: PendingChunk): number {
  return pending.key ?? pending.seq;
}

/** Highest acked sequence (watermark - 1) for a channel, from store state. */
export function highestAckedForChannel(state: StoreState, channel: number): number {
  if (channel === 0) return state.highestAckedSequence;
  return state.highestAckedByChannel?.[String(channel)] ?? -1;
}

/**
 * Durable per-session chunk store.
 *
 * # Watermark semantics (server-side convention, per channel)
 *
 * A server ack `watermark: N` for channel `c` means "channel-c chunks with
 * sequence index 0..N-1 are durably written". Therefore:
 *
 * - a channel-`c` chunk with seq `s` is UNACKED iff `s >= watermark`,
 *   equivalently `s > highestAckedForChannel(state, c)` where that value is
 *   `watermark - 1`;
 * - `pruneChunks(watermark, c)` advances channel `c`'s acked watermark to
 *   `max(current, watermark - 1)` (duplicate/out-of-order acks never regress it)
 *   and removes channel-`c` pending chunks with `seq < watermark`;
 * - `getUnackedChunks()` returns pending chunks whose `seq` exceeds their own
 *   channel's acked watermark;
 * - the initial acked watermark for every channel is -1 (nothing acked).
 * - with a single (channel-0) stream, `pruneChunks(watermark)` behaves exactly
 *   as the pre-multi-channel API did.
 */
export interface OPFSStore {
  /** Open (or re-open) the session, restoring persisted state if present. */
  init(sessionId: string): Promise<void>;
  /**
   * Append a full frame (9- or 10-byte header + payload) to the chunk log.
   *
   * @param frame The full framed bytes.
   * @param key Optional explicit durability key ({@link frameKey}). When
   *   omitted, the sequence index is decoded from the frame header bytes
   *   0..3 (channel-0/V1 behavior).
   */
  appendChunk(frame: ArrayBuffer, key?: number): Promise<void>;
  /** Return framed bytes for every pending chunk not yet acked on its channel. */
  getUnackedChunks(): Promise<ArrayBuffer[]>;
  /**
   * Mark channel-`channel` chunks with `seq < watermark` as acked and drop
   * them from pending. Default channel 0 (V1 behavior).
   */
  pruneChunks(watermark: number, channel?: number): Promise<void>;
  /** Return a copy of the persisted store state. */
  getState(): Promise<StoreState>;
  /** Merge a partial state (e.g. deliveryPath) and persist. */
  updateState(partial: Partial<StoreState>): Promise<void>;
  /** Remove all persisted data for the current session. */
  deleteSession(): Promise<void>;
  /** Release worker/connection resources when supported by the backend. */
  dispose?(): void;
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
    highestAckedByChannel: state.highestAckedByChannel
      ? { ...state.highestAckedByChannel }
      : undefined,
    pendingChunks: state.pendingChunks.map((p) => ({
      seq: p.seq,
      offset: p.offset,
      length: p.length,
      key: p.key,
      channel: p.channel,
    })),
  };
}

/** Runtime type guard for values parsed from `state.json` or message boundaries. */
export function isStoreState(value: unknown): value is StoreState {
  if (typeof value !== "object" || value === null) return false;
  const record = value as Record<string, unknown>;
  if (typeof record.highestAckedSequence !== "number") return false;
  if (record.deliveryPath !== "primary" && record.deliveryPath !== "fallback") return false;
  if (!Array.isArray(record.pendingChunks)) return false;
  if (!record.pendingChunks.every(isPendingChunk)) return false;
  if (record.highestAckedByChannel === undefined) return true;
  if (typeof record.highestAckedByChannel !== "object" || record.highestAckedByChannel === null) {
    return false;
  }
  return Object.values(record.highestAckedByChannel).every((v) => typeof v === "number");
}

function isPendingChunk(value: unknown): value is PendingChunk {
  if (typeof value !== "object" || value === null) return false;
  const record = value as Record<string, unknown>;
  const optionalNumber = (v: unknown): boolean => v === undefined || typeof v === "number";
  return (
    typeof record.seq === "number" &&
    typeof record.offset === "number" &&
    typeof record.length === "number" &&
    optionalNumber(record.key) &&
    optionalNumber(record.channel)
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

  public async appendChunk(frame: ArrayBuffer, key?: number): Promise<void> {
    const session = this.requireSession();
    const seq = new DataView(frame).getUint32(0);
    const channel = key === undefined ? 0 : Math.floor(key / 4294967296);
    const storeKey = key ?? seq;
    session.frames.set(storeKey, frame);
    session.state.pendingChunks.push({
      seq,
      offset: 0,
      length: frame.byteLength,
      key: key === undefined ? undefined : storeKey,
      channel: channel === 0 ? undefined : channel,
    });
  }

  public async getUnackedChunks(): Promise<ArrayBuffer[]> {
    const session = this.requireSession();
    const result: ArrayBuffer[] = [];
    for (const pending of session.state.pendingChunks) {
      if (pending.seq <= highestAckedForChannel(session.state, pendingChannel(pending))) continue;
      const frame = session.frames.get(pendingKey(pending));
      if (frame === undefined) {
        throw new Error(`frame for seq ${pending.seq} missing from store`);
      }
      result.push(frame);
    }
    return result;
  }

  public async pruneChunks(watermark: number, channel = 0): Promise<void> {
    const session = this.requireSession();
    const previous = highestAckedForChannel(session.state, channel);
    const acked = Math.max(previous, watermark - 1);
    if (channel === 0) {
      session.state.highestAckedSequence = acked;
    } else {
      session.state.highestAckedByChannel = {
        ...session.state.highestAckedByChannel,
        [String(channel)]: acked,
      };
    }
    for (const pending of session.state.pendingChunks) {
      if (pendingChannel(pending) === channel && pending.seq <= acked) {
        session.frames.delete(pendingKey(pending));
      }
    }
    session.state.pendingChunks = session.state.pendingChunks.filter(
      (p) => pendingChannel(p) !== channel || p.seq > acked,
    );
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

  public appendChunk(frame: ArrayBuffer, key?: number): Promise<void> {
    return this.request({ type: "appendChunk", frame, key }).then(() => undefined);
  }

  public async getUnackedChunks(): Promise<ArrayBuffer[]> {
    const result = await this.request({ type: "getUnackedChunks" });
    if (Array.isArray(result) && result.every((item) => item instanceof ArrayBuffer)) {
      return result;
    }
    throw new Error("worker returned invalid chunk list");
  }

  public pruneChunks(watermark: number, channel = 0): Promise<void> {
    return this.request({ type: "pruneChunks", watermark, channel }).then(() => undefined);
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
