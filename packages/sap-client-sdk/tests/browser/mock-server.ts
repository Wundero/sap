/**
 * Local mock server for the SAP client SDK Playwright suite.
 *
 * Started by `playwright.config.ts` as its `webServer`. It:
 *
 * 1. Builds the SDK bundle + the OPFS worker (the worker must be emitted
 *    alongside `dist/index.js` because the bundle references it via
 *    `new URL("./opfs-worker.ts", import.meta.url)`).
 * 2. Serves the test fixtures (`tests/browser/fixtures/*`) and the built
 *    `dist/` artifacts as static files.
 * 3. Implements the two delivery protocols the SDK speaks:
 *      - Primary WebSocket: `/v1/live-sessions/{id}/stream?access_token=...`
 *        (acks `{"type":"ack","watermark":N}`, sends `{"type":"ack","watermark":0}` on open).
 *      - Fallback HTTP: `POST /v1/fallback-ingest/{id}/chunks`
 *        (responds `{"ack":true,"watermark":N}`).
 * 4. Tracks received frames per session in memory and exposes them at
 *    `GET /__chunks/{id}` for server-side assertions, plus `POST /__reset`.
 */

import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";

const PORT = 4000;
const FRAME_HEADER_SIZE = 9;

// Package root is two levels up from tests/browser/.
const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = resolve(here, "..", "..");

// ---------------------------------------------------------------------------
// Build the SDK + worker before serving.
// ---------------------------------------------------------------------------

function runBun(args: string[]): void {
  const result = spawnSync(process.execPath, args, { cwd: packageRoot, stdio: "inherit" });
  if (result.status !== 0) {
    throw new Error(`build step failed: bun ${args.join(" ")}`);
  }
}

runBun(["build", "./src/index.ts", "--outdir", "./dist", "--target", "browser"]);
runBun(["build", "./src/sw.ts", "--outdir", "./dist", "--target", "browser"]);
// The main bundle resolves its OPFS worker at "./opfs-worker.ts" relative to
// itself, so the worker must live at dist/opfs-worker.ts (JS content, .ts name).
runBun(["build", "./src/opfs-worker.ts", "--outfile", "./dist/opfs-worker.ts", "--target", "browser"]);

// ---------------------------------------------------------------------------
// Frame codec (server side) — mirrors the wire format the SDK produces.
// ---------------------------------------------------------------------------

interface Frame {
  seq: number;
  flags: number;
  payloadLength: number;
  payloadBase64: string;
}

interface SessionState {
  frames: Map<number, Frame>;
  watermark: number;
}

const sessions = new Map<string, SessionState>();

function getSession(id: string): SessionState {
  let state = sessions.get(id);
  if (state === undefined) {
    state = { frames: new Map(), watermark: 0 };
    sessions.set(id, state);
  }
  return state;
}

function decodeFrame(bytes: Uint8Array): Frame {
  if (bytes.byteLength < FRAME_HEADER_SIZE) {
    throw new Error(`frame too short: ${bytes.byteLength} bytes`);
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const seq = view.getUint32(0);
  const payloadLength = view.getUint32(4);
  const flags = view.getUint8(8);
  const payload = bytes.slice(FRAME_HEADER_SIZE, FRAME_HEADER_SIZE + payloadLength);
  return { seq, flags, payloadLength, payloadBase64: Buffer.from(payload).toString("base64") };
}

/** Record a frame for a session and return the new watermark (seq + 1). */
function ingest(sessionId: string, bytes: Uint8Array): number {
  const state = getSession(sessionId);
  const frame = decodeFrame(bytes);
  state.frames.set(frame.seq, frame);
  state.watermark = Math.max(state.watermark, frame.seq + 1);
  return state.watermark;
}

function orderedFrames(state: SessionState): Frame[] {
  return [...state.frames.entries()]
    .sort((a, b) => a[0] - b[0])
    .map(([, frame]) => frame);
}

// ---------------------------------------------------------------------------
// Static file map.
// ---------------------------------------------------------------------------

const staticFiles: Record<string, { path: string; type: string }> = {
  "/": { path: "tests/browser/fixtures/index.html", type: "text/html; charset=utf-8" },
  "/index.html": { path: "tests/browser/fixtures/index.html", type: "text/html; charset=utf-8" },
  "/harness.js": { path: "tests/browser/fixtures/harness.js", type: "text/javascript; charset=utf-8" },
  "/dist/index.js": { path: "dist/index.js", type: "text/javascript; charset=utf-8" },
  // .ts extension on the wire, but JavaScript content + explicit JS MIME type.
  "/dist/opfs-worker.ts": { path: "dist/opfs-worker.ts", type: "text/javascript; charset=utf-8" },
  "/dist/sw.js": { path: "dist/sw.js", type: "text/javascript; charset=utf-8" },
  "/sw.js": { path: "dist/sw.js", type: "text/javascript; charset=utf-8" },
};

function serveStatic(urlPath: string): Response {
  const entry = staticFiles[urlPath];
  if (entry === undefined) {
    return new Response("not found", { status: 404 });
  }
  return new Response(Bun.file(resolve(packageRoot, entry.path)), {
    headers: { "Content-Type": entry.type },
  });
}

// ---------------------------------------------------------------------------
// Fallback HTTP ingest.
// ---------------------------------------------------------------------------

async function handleFallback(sessionId: string, request: Request): Promise<Response> {
  const bytes = new Uint8Array(await request.arrayBuffer());
  const watermark = ingest(sessionId, bytes);
  return Response.json({ ack: true, watermark });
}

// ---------------------------------------------------------------------------
// Server.
// ---------------------------------------------------------------------------

Bun.serve({
  port: PORT,
  fetch(request, server) {
    const url = new URL(request.url);
    const path = url.pathname;

    if (path === "/__health") {
      return new Response("ok", { status: 200 });
    }

    if (path === "/__reset" && request.method === "POST") {
      sessions.clear();
      return new Response("ok", { status: 200 });
    }

    if (path.startsWith("/__chunks/")) {
      const sessionId = path.slice("/__chunks/".length);
      const state = getSession(sessionId);
      return Response.json({ watermark: state.watermark, chunks: orderedFrames(state) });
    }

    // Primary WebSocket upgrade.
    if (path.startsWith("/v1/live-sessions/") && path.endsWith("/stream")) {
      const sessionId = path.slice("/v1/live-sessions/".length, -"/stream".length);
      if (server.upgrade(request, { data: { sessionId } })) {
        return undefined;
      }
      return new Response("upgrade failed", { status: 400 });
    }

    // Fallback HTTP ingest.
    if (path.startsWith("/v1/fallback-ingest/") && path.endsWith("/chunks")) {
      const sessionId = path.slice("/v1/fallback-ingest/".length, -"/chunks".length);
      return handleFallback(sessionId, request);
    }

    return serveStatic(path);
  },
  websocket: {
    open(ws) {
      ws.send(JSON.stringify({ type: "ack", watermark: 0 }));
    },
    message(ws, message) {
      const sessionId = (ws.data as { sessionId: string }).sessionId;
      if (typeof message === "string") return; // ignore text frames
      const watermark = ingest(sessionId, message as Uint8Array);
      ws.send(JSON.stringify({ type: "ack", watermark }));
    },
  },
});

console.log(`[mock-server] listening on http://localhost:${PORT}`);
