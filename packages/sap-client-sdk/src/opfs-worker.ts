/**
 * OPFS worker: runs `FileSystemSyncAccessHandle` operations off the main thread.
 *
 * # On-disk layout (authoritative contract)
 *
 * Under the OPFS root directory:
 *
 * ```
 * sap-sessions/{sessionId}/
 *   chunks.bin   — append-only log of FULL frames (9-byte V1 header, or
 *                  10-byte V2 header when the frame carries a channel byte),
 *                  written at the current end-of-file cursor
 *   state.json   — { "highestAckedSequence": number,
 *                    "deliveryPath": "primary"|"fallback",
 *                    "highestAckedByChannel"?: { [channel: string]: number },
 *                    "pendingChunks": [{ seq, offset, length, key?, channel? }] }
 * ```
 *
 * `pendingChunks[].offset` is the byte offset of the frame inside `chunks.bin`;
 * `length` is the full frame length. `pruneChunks` never truncates `chunks.bin`
 * — it only rewrites `state.json`. `deleteSession` removes the whole session
 * directory. The main thread (opfs-store.ts), delivery (Task 3) and the
 * service worker (Task 4) all rely on this layout.
 *
 * Multi-channel sessions key pending frames on a composite
 * `key = channelIndex * 2^32 + sequenceIndex` (opfs-store `frameKey`); watermarks
 * are tracked per channel (`highestAckedByChannel` for channels > 0).
 * This file is a self-contained worker entry; the main bundle references it
 * only via a worker URL, never by importing it.
 */

import { cloneStoreState, createInitialStoreState, isStoreState, pendingChannel, highestAckedForChannel } from "./opfs-store";
import type { StoreState } from "./opfs-store";

/** Requests the main thread sends to the worker (id correlates the response). */
export type WorkerRequest =
  | { id: number; type: "init"; sessionId: string }
  | { id: number; type: "appendChunk"; frame: ArrayBuffer; key?: number }
  | { id: number; type: "getUnackedChunks" }
  | { id: number; type: "pruneChunks"; watermark: number; channel?: number }
  | { id: number; type: "getState" }
  | { id: number; type: "updateState"; partial: Partial<StoreState> }
  | { id: number; type: "deleteSession" };

/** Responses the worker sends back to the main thread. */
export type WorkerResponse =
  | { id: number; ok: true; result?: unknown }
  | { id: number; ok: false; error: string };

/** A {@link WorkerRequest} without the correlation id (the proxy assigns it). */
export type WorkerRequestNoId = WorkerRequest extends infer T
  ? T extends WorkerRequest
    ? Omit<T, "id">
    : never
  : never;

const SESSIONS_DIR = "sap-sessions";
const CHUNKS_FILE = "chunks.bin";
const STATE_FILE = "state.json";

let root: FileSystemDirectoryHandle | null = null;
let sessionDir: FileSystemDirectoryHandle | null = null;
let stateFileHandle: FileSystemFileHandle | null = null;
let chunksHandle: FileSystemSyncAccessHandle | null = null;
let state: StoreState | null = null;
let sessionId: string | null = null;

let requestQueue: Promise<void> = Promise.resolve();

self.onmessage = (event: MessageEvent) => {
  const request: unknown = event.data;
  if (!isWorkerRequest(request)) {
    self.postMessage({ id: -1, ok: false, error: "invalid worker request" } satisfies WorkerResponse);
    return;
  }
  // Serialize mutations: concurrent appendChunk/pruneChunks would otherwise
  // persist stale state and drop pending frames.
  requestQueue = requestQueue.then(async () => {
    try {
      const result = await handleRequest(request);
      self.postMessage({ id: request.id, ok: true, result } satisfies WorkerResponse);
    } catch (error: unknown) {
      self.postMessage({ id: request.id, ok: false, error: errorMessage(error) } satisfies WorkerResponse);
    }
  });
};

async function handleRequest(request: WorkerRequest): Promise<unknown> {
  switch (request.type) {
    case "init":
      await init(request.sessionId);
      return undefined;
    case "appendChunk":
      await appendChunk(request.frame, request.key);
      return undefined;
    case "getUnackedChunks":
      return getUnackedChunks();
    case "pruneChunks":
      await pruneChunks(request.watermark, request.channel);
      return undefined;
    case "getState":
      return getState();
    case "updateState":
      await updateState(request.partial);
      return undefined;
    case "deleteSession":
      await deleteSession();
      return undefined;
  }
}

/**
 * Open (or re-open) the session: request persistent storage, create the
 * session directory, open `chunks.bin` via SyncAccessHandle, and load
 * `state.json` (creating it with initial state when absent).
 */
async function init(session: string): Promise<void> {
  await navigator.storage.persist();
  root = await navigator.storage.getDirectory();
  const sessionsDir = await root.getDirectoryHandle(SESSIONS_DIR, { create: true });
  sessionDir = await sessionsDir.getDirectoryHandle(session, { create: true });
  const chunkFile = await sessionDir.getFileHandle(CHUNKS_FILE, { create: true });
  chunksHandle = await chunkFile.createSyncAccessHandle();
  const stateFile = await sessionDir.getFileHandle(STATE_FILE, { create: true });
  const existing = await stateFile.getFile();
  if (existing.size === 0) {
    state = createInitialStoreState();
    await writeStateFile(stateFile, state);
  } else {
    state = parseStateFile(await existing.text());
  }
  stateFileHandle = stateFile;
  sessionId = session;
}

/** Append a full frame at the current end of `chunks.bin` and record it. */
async function appendChunk(frame: ArrayBuffer, key?: number): Promise<void> {
  const current = requireSession();
  // SyncAccessHandle methods are synchronous by spec.
  const offset = current.chunksHandle.getSize();
  current.chunksHandle.write(new Uint8Array(frame), { at: offset });
  // Decode seq from the frame header's first 4 bytes (u32 big-endian).
  const seq = new DataView(frame).getUint32(0);
  const channel = key === undefined ? 0 : Math.floor(key / 4294967296);
  current.state.pendingChunks.push({
    seq,
    offset,
    length: frame.byteLength,
    key: key === undefined ? undefined : key,
    channel: channel === 0 ? undefined : channel,
  });
  await persistState();
}

/** Return framed bytes for pending chunks not yet acked on their channel. */
async function getUnackedChunks(): Promise<ArrayBuffer[]> {
  const current = requireSession();
  const result: ArrayBuffer[] = [];
  for (const pending of current.state.pendingChunks) {
    if (pending.seq <= highestAckedForChannel(current.state, pendingChannel(pending))) continue;
    const buffer = new ArrayBuffer(pending.length);
    current.chunksHandle.read(new Uint8Array(buffer), { at: pending.offset });
    result.push(buffer);
  }
  return result;
}

/**
 * Mark channel-`channel` chunks with `seq < watermark` as acked. Sets that
 * channel's acked watermark to `watermark - 1`, drops those pending entries,
 * and persists `state.json`. `chunks.bin` is NOT truncated.
 */
async function pruneChunks(watermark: number, channel = 0): Promise<void> {
  const current = requireSession();
  const previous = highestAckedForChannel(current.state, channel);
  const acked = Math.max(previous, watermark - 1);
  if (channel === 0) {
    current.state.highestAckedSequence = acked;
  } else {
    current.state.highestAckedByChannel = {
      ...current.state.highestAckedByChannel,
      [String(channel)]: acked,
    };
  }
  current.state.pendingChunks = current.state.pendingChunks.filter(
    (p) => pendingChannel(p) !== channel || p.seq > acked,
  );
  await persistState();
}

function getState(): StoreState {
  return cloneStoreState(requireSession().state);
}

async function updateState(partial: Partial<StoreState>): Promise<void> {
  const current = requireSession();
  current.state = { ...current.state, ...partial };
  await persistState();
}

/** Close the sync handle and remove the session directory from OPFS. */
async function deleteSession(): Promise<void> {
  if (chunksHandle !== null) {
    chunksHandle.close();
    chunksHandle = null;
  }
  if (root !== null && sessionId !== null) {
    try {
      const sessionsDir = await root.getDirectoryHandle(SESSIONS_DIR);
      await sessionsDir.removeEntry(sessionId, { recursive: true });
    } catch (error) {
      if (!(error instanceof DOMException) || error.name !== "NotFoundError") throw error;
    }
  }
  state = null;
  sessionId = null;
  sessionDir = null;
  stateFileHandle = null;
  root = null;
}

interface SessionHandle {
  chunksHandle: FileSystemSyncAccessHandle;
  state: StoreState;
}

function requireSession(): SessionHandle {
  if (chunksHandle === null || state === null) {
    throw new Error("store not initialized: call init() first");
  }
  return { chunksHandle, state };
}

async function persistState(): Promise<void> {
  const current = requireSession();
  if (stateFileHandle === null) {
    throw new Error("state file not open: call init() first");
  }
  await writeStateFile(stateFileHandle, current.state);
}

async function writeStateFile(file: FileSystemFileHandle, next: StoreState): Promise<void> {
  const writable = await file.createWritable();
  await writable.write(JSON.stringify(next));
  await writable.close();
}

function parseStateFile(text: string): StoreState {
  const parsed: unknown = JSON.parse(text);
  if (!isStoreState(parsed)) {
    throw new Error("state.json has invalid format");
  }
  return parsed;
}

function isWorkerRequest(value: unknown): value is WorkerRequest {
  if (typeof value !== "object" || value === null) return false;
  const record = value as Record<string, unknown>;
  if (typeof record.id !== "number") return false;
  switch (record.type) {
    case "init":
      return typeof record.sessionId === "string";
    case "appendChunk": {
      if (!(record.frame instanceof ArrayBuffer)) return false;
      return record.key === undefined || typeof record.key === "number";
    }
    case "getUnackedChunks":
    case "getState":
    case "deleteSession":
      return true;
    case "pruneChunks": {
      if (typeof record.watermark !== "number") return false;
      return record.channel === undefined || typeof record.channel === "number";
    }
    case "updateState":
      return typeof record.partial === "object" && record.partial !== null;
    default:
      return false;
  }
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
