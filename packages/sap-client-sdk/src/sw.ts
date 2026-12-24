/**
 * Service worker background delivery tier for the SAP client SDK.
 *
 * This module is bundled SEPARATELY as the service worker script (`dist/sw.js`);
 * it is never imported by the main SDK bundle at runtime. Importing this module
 * in bun/node or on the browser main thread is safe: the top-level lifecycle
 * wiring runs only when `self` is a real `ServiceWorkerGlobalScope`.
 *
 * # Delivery model
 *
 * Background delivery ALWAYS uses the HTTP fallback path
 * (`POST {fallbackUrl}/v1/recordings/{sessionId}/chunks`): WebSockets in a
 * background service worker are unreliable (the worker may be killed between
 * events, tearing down the socket). Chunks are read from the OPFS store,
 * POSTed in sequence order, and pruned on server ack. Whatever cannot be
 * delivered stays in the store for the next flush (next sync event, next page
 * load, or the main thread's own delivery tier).
 *
 * # Session registry
 *
 * The service worker learns about sessions through a persisted registry the
 * MAIN thread writes to OPFS:
 *
 * ```
 * {OPFS root}/sap-sessions/registry.json
 *   = [{ sessionId, accessToken, fallbackUrl, recording? }]
 * ```
 *
 * The per-session `state.json` deliberately does NOT carry credentials, so the
 * registry is the single place where `accessToken`/`fallbackUrl` live for SW
 * use. The optional `recording` flag is set `true` by the main thread while a
 * recorder is actively capturing; the SW skips such sessions to avoid racing
 * the live recorder (deleting a session directory out from under an active
 * capture would lose data). The main thread clears the flag on `stop()`.
 *
 * Note on stores inside a service worker: `createStorage()` returns the
 * IndexedDB-backed store in SW context (a service worker cannot spawn the
 * dedicated `Worker` used by the OPFS SyncAccessHandle backend). The flush
 * logic itself is store-agnostic via the {@link FlushDeps} seam.
 */

import { createStorage, type OPFSStore } from "./opfs-store";
import { uploadFrameFromLocalFrame } from "./upload-frame";

/**
 * Everything the flush loop needs to deliver one session's backlog.
 */
export interface SessionData {
  /** Session ID (matches the URL path on the fallback ingest endpoint). */
  sessionId: string;
  /** Bearer access token for the fallback ingest endpoint. */
  accessToken: string;
  /** Base URL of the fallback ingest service (e.g. "https://fallback.example.com"). */
  fallbackUrl: string;
  /** Store holding the session's unacked chunks. */
  store: OPFSStore;
}

/**
 * Injectable environment dependencies for {@link flushUnackedChunks}.
 *
 * Tests inject fakes; the real service worker wires these from the session
 * registry and `fetch`.
 */
export interface FlushDeps {
  /** Enumerate sessions that may have undelivered chunks. */
  listSessions(): Promise<SessionData[]>;
  /**
   * POST one framed chunk to the fallback ingest endpoint.
   *
   * @returns The server watermark (chunks `0..N-1` are acked) on 200.
   * @throws On any failure — the chunk stays unacked in the store.
   */
  postChunk(fallbackUrl: string, sessionId: string, accessToken: string, frame: ArrayBuffer): Promise<number>;
}

/** Outcome of one flush pass over all registered sessions. */
export interface FlushResult {
  /** Number of chunks successfully delivered (and pruned) in this pass. */
  delivered: number;
  /** Number of chunks still unacked across all sessions after the pass. */
  remaining: number;
}

/**
 * Deliver every unacked chunk of every listed session via the HTTP fallback
 * path, in sequence order.
 *
 * Per session:
 * 1. `store.init(sessionId)` and read unacked frames, sorted by channel then
 *    sequence index.
 * 2. POST each frame; on success `pruneChunks(watermark, channel)` with the
 *    returned watermark and the frame's channel index. On the first failure,
 *    stop this session (its remaining chunks
 *    stay in the store) and continue with the next session.
 * 3. When the session ends with zero unacked chunks AND at least one chunk was
 *    delivered in this pass, `deleteSession()` cleans up its directory.
 *
 * A session that starts with zero unacked chunks is left untouched: with no
 * delivery happening there, deleting would risk racing a live recorder whose
 * queue happens to be momentarily empty. Session cleanup for that case is the
 * main thread's job (its sync-complete lifecycle owns `deleteSession`).
 *
 * @param deps Environment dependencies (sessions to flush + chunk transport).
 * @returns Totals: chunks delivered and chunks remaining across all sessions.
 */
export async function flushUnackedChunks(deps: FlushDeps): Promise<FlushResult> {
  const sessions = await deps.listSessions();
  let delivered = 0;
  let remaining = 0;
  for (const session of sessions) {
    await session.store.init(session.sessionId);
    const unacked = await session.store.getUnackedChunks();
    if (unacked.length === 0) continue;
    const ordered = [...unacked].sort(
      (a, b) => frameChannel(a) * 4294967296 + frameSequence(a) - (frameChannel(b) * 4294967296 + frameSequence(b)),
    );
    let sessionDelivered = 0;
    for (const frame of ordered) {
      try {
        const watermark = await deps.postChunk(session.fallbackUrl, session.sessionId, session.accessToken, frame);
        await session.store.pruneChunks(watermark, frameChannel(frame));
        sessionDelivered += 1;
      } catch {
        // Network failure (or store failure on prune): keep the rest of this
        // session's chunks; they are retried on the next flush.
        break;
      }
    }
    delivered += sessionDelivered;
    const unackedNow = await session.store.getUnackedChunks();
    remaining += unackedNow.length;
    if (unackedNow.length === 0 && sessionDelivered > 0) {
      await session.store.deleteSession();
    }
  }
  return { delivered, remaining };
}

/** Read the sequence index from a framed chunk's header (first 4 bytes). */
function frameSequence(frame: ArrayBuffer): number {
  return new DataView(frame).getUint32(0);
}

/**
 * Read the channel index from a framed chunk (0 for V1 frames): when the
 * `FLAG_HAS_CHANNEL` bit (0x04) is set at byte 8, the channel byte follows
 * at offset 9 — matching the Rust `sap-live-core` wire contract.
 */
function frameChannel(frame: ArrayBuffer): number {
  const view = new DataView(frame);
  if (view.byteLength < 10) return 0;
  if ((view.getUint8(8) & 0x04) === 0) return 0;
  return view.getUint8(9);
}

/** Entry of the persisted session registry (see module header for layout). */
export interface SessionRegistryEntry {
  /** Session ID (matches the URL path on the fallback ingest endpoint). */
  sessionId: string;
  /** Bearer access token for the fallback ingest endpoint. */
  accessToken: string;
  /** Base URL of the fallback ingest service. */
  fallbackUrl: string;
  /**
   * `true` while the main thread is actively recording this session; the
   * service worker skips such sessions. Omit when the session is flushable.
   */
  recording?: boolean;
}

/**
 * Persist the session registry to OPFS (`sap-sessions/registry.json`) for the
 * service worker to read. Main-thread helper — the SW only ever reads it.
 *
 * No-op when OPFS is unavailable (the SW delivery tier is unsupported in that
 * browser anyway).
 *
 * @param entries Full registry contents (this REPLACES the previous file).
 */
export async function writeSessionRegistry(entries: SessionRegistryEntry[]): Promise<void> {
  if (!hasOpfs()) return;
  const root = await navigator.storage.getDirectory();
  const dir = await root.getDirectoryHandle("sap-sessions", { create: true });
  const handle = await dir.getFileHandle("registry.json", { create: true });
  const writable = await handle.createWritable();
  await writable.write(JSON.stringify(entries));
  await writable.close();
}

/** True when the OPFS directory API (`StorageManager.getDirectory`) exists. */
function hasOpfs(): boolean {
  return typeof navigator !== "undefined" && typeof navigator.storage?.getDirectory === "function";
}

/** Read the session registry from OPFS; `[]` when absent or unreadable. */
async function readSessionRegistry(): Promise<SessionRegistryEntry[]> {
  if (!hasOpfs()) return [];
  const root = await navigator.storage.getDirectory();
  let dir: FileSystemDirectoryHandle;
  try {
    dir = await root.getDirectoryHandle("sap-sessions", { create: false });
  } catch {
    return [];
  }
  let handle: FileSystemFileHandle;
  try {
    handle = await dir.getFileHandle("registry.json", { create: false });
  } catch {
    return [];
  }
  const file = await handle.getFile();
  return parseSessionRegistry(await file.text());
}

/** Parse and validate registry JSON; malformed input yields `[]` (never throws). */
function parseSessionRegistry(raw: string): SessionRegistryEntry[] {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    console.warn("sap-client-sdk: session registry is not valid JSON; ignoring");
    return [];
  }
  if (!Array.isArray(parsed)) {
    console.warn("sap-client-sdk: session registry is not an array; ignoring");
    return [];
  }
  return parsed.filter(isSessionRegistryEntry);
}

/** Runtime type guard for {@link SessionRegistryEntry} values from JSON. */
function isSessionRegistryEntry(value: unknown): value is SessionRegistryEntry {
  if (typeof value !== "object" || value === null) return false;
  const record = value as Record<string, unknown>;
  const core =
    typeof record.sessionId === "string" &&
    typeof record.accessToken === "string" &&
    typeof record.fallbackUrl === "string";
  if (!core) return false;
  return record.recording === undefined || typeof record.recording === "boolean";
}

/** Build `SessionData` from the persisted registry, skipping active recordings. */
async function listRegisteredSessions(): Promise<SessionData[]> {
  const entries = await readSessionRegistry();
  const store = createStorage();
  return entries
    .filter((entry) => entry.recording !== true)
    .map((entry) => ({
      sessionId: entry.sessionId,
      accessToken: entry.accessToken,
      fallbackUrl: entry.fallbackUrl,
      store,
    }));
}

/** POST one frame to the fallback ingest endpoint; resolves the watermark on 200. */
async function postFrameToFallback(
  fallbackUrl: string,
  sessionId: string,
  accessToken: string,
  frame: ArrayBuffer,
): Promise<number> {
  const wireFrame = await uploadFrameFromLocalFrame(frame);
  const response = await fetch(`${fallbackUrl}/v1/recordings/${sessionId}/chunks`, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${accessToken}`,
      "Content-Type": "application/octet-stream",
    },
    body: wireFrame,
  });
  if (!response.ok) {
    throw new Error(`fallback ingest POST failed: HTTP ${response.status}`);
  }
  const payload: unknown = await response.json();
  if (typeof payload !== "object" || payload === null) {
    throw new Error("fallback ingest ack: expected a JSON object");
  }
  const watermark = (payload as Record<string, unknown>).watermark;
  if (typeof watermark !== "number") {
    throw new Error("fallback ingest ack: missing numeric watermark");
  }
  return watermark;
}

/** One flush pass against the real environment (registry + fetch). */
async function runFlush(): Promise<FlushResult> {
  return flushUnackedChunks({
    listSessions: listRegisteredSessions,
    postChunk: postFrameToFallback,
  });
}

/** Runtime guard for the `{ type: "sap-flush" }` control message from the main thread. */
function isSapFlushMessage(data: unknown): data is { type: "sap-flush" } {
  if (typeof data !== "object" || data === null) return false;
  return (data as Record<string, unknown>).type === "sap-flush";
}

/**
 * Minimal structural view of the service-worker `ExtendableEvent`
 * (the full type lives in the `WebWorker` lib, which is not in this package's
 * tsconfig — only the members used here are declared).
 */
export interface SwExtendableEvent {
  /** Extend the event's lifetime until `promise` settles. */
  waitUntil(promise: Promise<unknown>): void;
}

/** Minimal structural view of the Background Sync `SyncEvent`. */
export interface SwSyncEvent extends SwExtendableEvent {
  /** The sync registration tag that fired this event. */
  readonly tag: string;
}

/** Minimal structural view of the service-worker `ExtendableMessageEvent`. */
export interface SwExtendableMessageEvent extends SwExtendableEvent {
  /** Structured-cloned message data from the main thread. */
  readonly data: unknown;
}

/**
 * Minimal structural view of the service worker global scope — only the
 * members this module uses (see {@link SwExtendableEvent} for why the full
 * `WebWorker` lib types are not used).
 */
export interface SwServiceWorkerScope {
  /** Move to the active state as soon as the previous worker dies. */
  skipWaiting(): Promise<void>;
  /** Take control of all currently-open pages. */
  clients: { claim(): Promise<void> };
  addEventListener(type: "install" | "activate", listener: (event: SwExtendableEvent) => void): void;
  addEventListener(type: "sync", listener: (event: SwSyncEvent) => void): void;
  addEventListener(type: "message", listener: (event: SwExtendableMessageEvent) => void): void;
}

/**
 * Attach the service worker event listeners to a scope:
 *
 * - `install` → `skipWaiting()` (activate as soon as the previous SW dies);
 * - `activate` → `clients.claim()` (control open pages immediately);
 * - `sync` with tag `"sap-delivery"` → background flush (Chromium);
 * - `message` with `{ type: "sap-flush" }` → flush (Firefox/Safari fallback,
 *   triggered by the main thread on load / visibility / online).
 *
 * Exported so tests can exercise the lifecycle wiring with a mock scope; the
 * module also auto-binds itself when imported inside a real service worker.
 *
 * @param scope The service worker global scope to bind.
 */
export function bindServiceWorkerLifecycle(scope: SwServiceWorkerScope): void {
  scope.addEventListener("install", (event: SwExtendableEvent) => {
    event.waitUntil(scope.skipWaiting());
  });
  scope.addEventListener("activate", (event: SwExtendableEvent) => {
    event.waitUntil(scope.clients.claim());
  });
  scope.addEventListener("sync", (event: SwSyncEvent) => {
    if (event.tag === "sap-delivery") {
      event.waitUntil(runFlush());
    }
  });
  scope.addEventListener("message", (event: SwExtendableMessageEvent) => {
    if (isSapFlushMessage(event.data)) {
      event.waitUntil(runFlush());
    }
  });
}

/**
 * Resolve `self` to a service worker global scope when running inside a real
 * service worker, else `null`. Feature detection keeps the module importable
 * in bun/node and on the browser main thread.
 */
function detectServiceWorkerScope(): SwServiceWorkerScope | null {
  const ctor = (globalThis as { ServiceWorkerGlobalScope?: unknown }).ServiceWorkerGlobalScope;
  if (typeof ctor !== "function") return null;
  if (typeof self === "undefined") return null;
  if (!(self instanceof ctor)) return null;
  // Runtime-checked cast: `instanceof` above proved `self` IS a SW global scope.
  return self as unknown as SwServiceWorkerScope;
}

// Auto-bind lifecycle handlers when loaded as a real service worker script.
const serviceWorkerScope = detectServiceWorkerScope();
if (serviceWorkerScope !== null) {
  bindServiceWorkerLifecycle(serviceWorkerScope);
}
