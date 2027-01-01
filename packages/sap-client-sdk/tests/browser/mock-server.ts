/**
 * Local mock server for the SAP client SDK Playwright suite.
 *
 * Implements an in-memory subset of the real recordings API: REST, WebSocket
 * upload/events, HTTP chunk fallback, checksum validation, drafts, transcript
 * revisions, and test-control transcript injection. This exercises the real
 * browser SDK against real browser WebSocket/OPFS/Crypto APIs without needing
 * Postgres or the Rust server in the test process.
 */

import { createHash, randomUUID } from "node:crypto";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { dirname, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";

const PORT = 4000;
const UPLOAD_HEADER_SIZE = 48;
const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = resolve(here, "..", "..");
const repositoryRoot = resolve(packageRoot, "..", "..");
const directModelRoot = resolve(here, "fixtures", "direct-model");
const directModelRaw = readFileSync(resolve(directModelRoot, "model.bin"));
const directModelGzip = readFileSync(resolve(directModelRoot, "model.bin.gz"));
const directRequestCounts = new Map<string, number>();

function modelDir(env: string): string | null {
  const configured = process.env[env];
  return configured !== undefined && configured.length > 0 ? configured : null;
}

function whistleModelPath(): string | null {
  return modelDir("SAP_WHISTLE_MODEL_PATH");
}

function onDeviceModelDir(modelId: string): string | null {
  switch (modelId) {
    case "moonshine-tiny":
      return modelDir("SAP_MOONSHINE_TINY_DIR");
    case "moonshine-small":
      return modelDir("SAP_MOONSHINE_SMALL_DIR");
    case "parakeet-v3":
      return modelDir("SAP_PARAKEET_DIR");
    default:
      return null;
  }
}

function serveTinyAsrMirror(path: string): Response {
  const name = decodeURIComponent(path.slice("/tinyasr-mirror/".length));
  if (name.includes("/") || name.includes("..") || name.length === 0) {
    return new Response("not found", { status: 404 });
  }
  const file = resolve(here, "fixtures", "tinyasr", name);
  if (!existsSync(file)) return new Response("not found", { status: 404 });
  const body = readFileSync(file);
  return new Response(body, {
    status: 200,
    headers: {
      "Access-Control-Allow-Origin": "*",
      "Content-Type": "application/octet-stream",
      "Content-Length": String(body.length),
      "Cache-Control": "no-store",
    },
  });
}

function serveDirectMirror(path: string): Response {
  const name = decodeURIComponent(path.slice("/direct-mirror/".length));
  const headers: Record<string, string> = {
    "Access-Control-Allow-Origin": "*",
    "Access-Control-Expose-Headers": "Content-Length, Content-Range, Retry-After",
    "Cache-Control": "no-store",
  };
  if (name === "missing.bin") {
    return new Response("missing", { status: 404, headers });
  }
  if (name.startsWith("always-429")) {
    return new Response("slow down", {
      status: 429,
      headers: { ...headers, "Retry-After": "0" },
    });
  }
  if (name.startsWith("flaky-429")) {
    const count = (directRequestCounts.get(name) ?? 0) + 1;
    directRequestCounts.set(name, count);
    if (count === 1) {
      return new Response("slow down", {
        status: 429,
        headers: { ...headers, "Retry-After": "0" },
      });
    }
    return new Response(directModelRaw, {
      status: 200,
      headers: {
        ...headers,
        "Content-Type": "application/octet-stream",
        "Content-Length": String(directModelRaw.length),
      },
    });
  }
  if (name.startsWith("slow-")) {
    let timer: ReturnType<typeof setInterval> | undefined;
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new Uint8Array(1024));
        timer = setInterval(() => {
          try {
            controller.enqueue(new Uint8Array(1024));
          } catch {
            if (timer !== undefined) clearInterval(timer);
          }
        }, 50);
      },
      cancel() {
        if (timer !== undefined) clearInterval(timer);
      },
    });
    return new Response(stream, {
      status: 200,
      headers: { ...headers, "Content-Type": "application/octet-stream" },
    });
  }
  if (name === "wrong.bin") {
    const wrong = new Uint8Array(directModelRaw);
    wrong[0] = wrong[0]! ^ 0xff;
    return new Response(wrong, {
      status: 200,
      headers: {
        ...headers,
        "Content-Type": "application/octet-stream",
        "Content-Length": String(wrong.length),
      },
    });
  }
  if (name === "model.bin" || name === "plain.bin") {
    return new Response(directModelRaw, {
      status: 200,
      headers: {
        ...headers,
        "Content-Type": "application/octet-stream",
        "Content-Length": String(directModelRaw.length),
      },
    });
  }
  if (name === "pack.tzf.gz" || name === "model.bin.gz") {
    return new Response(directModelGzip, {
      status: 200,
      headers: {
        ...headers,
        "Content-Type": "application/gzip",
        "Content-Length": String(directModelGzip.length),
      },
    });
  }
  return new Response("not found", { status: 404, headers });
}

function serveTtsMirror(path: string): Response {
  const name = decodeURIComponent(path.slice("/tts-mirror/".length));
  const headers: Record<string, string> = {
    "Access-Control-Allow-Origin": "*",
    "Cache-Control": "no-store",
  };
  const root = resolve(here, "fixtures", "tts-model");
  const file = resolve(root, name);
  if (
    name.length === 0 ||
    name.includes("..") ||
    name.startsWith("/") ||
    name.includes("\\") ||
    !file.startsWith(`${root}${sep}`)
  ) {
    return new Response("not found", { status: 404, headers });
  }
  if (!existsSync(file)) return new Response("not found", { status: 404, headers });
  const body = readFileSync(file);
  return new Response(body, {
    status: 200,
    headers: {
      ...headers,
      "Content-Type": name.endsWith(".json") ? "application/json" : "application/octet-stream",
      "Content-Length": String(body.length),
    },
  });
}

function serveOnDeviceModel(modelId: string, file: string): Response | null {
  const dir = onDeviceModelDir(modelId);
  if (dir === null || file.length === 0 || file.includes("/") || file.includes("..")) return null;
  const path = resolve(dir, file);
  if (!existsSync(path)) return null;
  const body = Bun.file(path);
  return new Response(body, {
    status: 200,
    headers: {
      "Content-Type": "application/octet-stream",
      "Content-Length": String(body.size),
    },
  });
}

function runBun(args: string[], cwd = packageRoot): void {
  const result = spawnSync(process.execPath, args, { cwd, stdio: "inherit" });
  if (result.status !== 0) {
    throw new Error(`build step failed: bun ${args.join(" ")}`);
  }
}

runBun([
  "build",
  "./src/index.ts",
  "./src/sw.ts",
  "./src/local-entry.ts",
  "./src/tinyasr-worker.ts",
  "--outdir",
  "./dist",
  "--target",
  "browser",
]);
runBun(["build", "./src/opfs-worker.ts", "--outfile", "./dist/opfs-worker.ts", "--target", "browser"]);
const reactRoot = resolve(packageRoot, "..", "sap-client-sdk-react");
runBun(
  [
    "build",
    "./tests/browser/harness.tsx",
    "--outfile",
    resolve(packageRoot, "dist/react-harness.js"),
    "--target",
    "browser",
  ],
  reactRoot,
);

interface StoredChunk {
  streamId: number;
  channelIndex: number;
  seq: number;
  payload: Uint8Array;
  checksum: string;
}

interface TranscriptEntry {
  stream: number;
  channel: number;
  revision: number;
  status: "final" | "superseded";
  text: string;
  createdAt: string;
}

interface DraftRecord {
  draft_id: string;
  revision: number;
  stream_id: number;
  channel_index: number;
  start_ms: number;
  end_ms: number;
  text: string;
}

interface RecordingState {
  id: string;
  source: "live" | "upload";
  title: string | null;
  status: string;
  media_type: string;
  policy: Record<string, unknown>;
  draft_mode: "server" | "client";
  expected_size_bytes: number | null;
  checksum_sha256: string | null;
  chunks: Map<string, StoredChunk>;
  nextSeq: Map<string, number>;
  bytesByPart: Map<string, number>;
  drafts: Map<string, DraftRecord>;
  finalHistory: TranscriptEntry[];
  finalCurrent: Map<string, TranscriptEntry>;
  provisional: string | null;
  events: Array<{ id: number; type: string; data: Record<string, unknown> }>;
  cursor: number;
  finalized: boolean;
  createdAt: string;
  subscribers: Set<{ send(data: string): void }>;
}

const recordings = new Map<string, RecordingState>();

function isoNow(): string {
  return new Date().toISOString();
}

function newRecording(body: Record<string, any>, id = `rec-${randomUUID()}`): RecordingState {
  const state: RecordingState = {
    id,
    source: body.source === "live" ? "live" : "upload",
    title: body.title ?? null,
    status: body.source === "live" ? "recording" : "uploading",
    media_type: body.media_type ?? "audio/webm",
    policy: body.policy ?? {},
    draft_mode: body.draft_mode === "client" ? "client" : "server",
    expected_size_bytes: body.expected_size_bytes ?? null,
    checksum_sha256: body.checksum_sha256 ?? null,
    chunks: new Map(),
    nextSeq: new Map(),
    bytesByPart: new Map(),
    drafts: new Map(),
    finalHistory: [],
    finalCurrent: new Map(),
    provisional: null,
    events: [],
    cursor: 0,
    finalized: false,
    createdAt: isoNow(),
    subscribers: new Set(),
  };
  recordings.set(id, state);
  return state;
}

function getRecording(id: string): RecordingState {
  const existing = recordings.get(id);
  if (existing !== undefined) return existing;
  // Legacy capture tests create only a session/recording id and connect directly.
  return newRecording({ source: "live", title: null }, id);
}

function transcriptValue(text: string, status: "provisional" | "final"): Record<string, unknown> {
  return {
    status,
    language: null,
    utterances: [
      {
        id: randomUUID(),
        start_ms: 0,
        end_ms: 100,
        text,
        speaker: null,
        words: [],
      },
    ],
    model_provenance: [
      {
        model: "mock-asr",
        version: "1",
        purpose: "asr",
        status: "succeeded",
        error: null,
        manifest_id: null,
      },
    ],
  };
}

function partsOf(state: RecordingState): Array<Record<string, unknown>> {
  const keys = new Set<string>();
  for (const chunk of state.chunks.values()) keys.add(`${chunk.streamId}:${chunk.channelIndex}`);
  for (const key of state.nextSeq.keys()) keys.add(key);
  for (const key of state.finalCurrent.keys()) keys.add(key);
  return [...keys]
    .map((key) => {
      const [stream, channel] = key.split(":").map(Number);
      const current = state.finalCurrent.get(key);
      const revision = state.finalHistory.filter(
        (entry) => entry.stream === stream && entry.channel === channel,
      ).length;
      return {
        stream_id: stream,
        channel_index: channel,
        status: current ? "ready" : state.finalized ? "processing" : "uploading",
        audio_id: `audio-${state.id}-${stream}-${channel}`,
        job_id: `job-${state.id}-${stream}-${channel}`,
        job_status: state.finalized ? "running" : null,
        acked_chunks: state.nextSeq.get(key) ?? 0,
        next_sequence: state.nextSeq.get(key) ?? 0,
        bytes_acked: state.bytesByPart.get(key) ?? 0,
        revision,
        transcript: current ? transcriptValue(current.text, "final") : null,
      };
    })
    .sort((left, right) => {
      return (
        Number(left.stream_id) - Number(right.stream_id) ||
        Number(left.channel_index) - Number(right.channel_index)
      );
    });
}

function snapshot(state: RecordingState): Record<string, unknown> {
  const parts = partsOf(state);
  let status = state.status;
  if (!state.finalized) {
    status = state.source === "live" ? "recording" : "uploading";
  } else if (parts.length > 0 && parts.every((part) => part.transcript !== null)) {
    status = "ready";
  } else {
    status = "processing";
  }
  state.status = status;
  return {
    id: state.id,
    source: state.source,
    title: state.title,
    created_at: state.createdAt,
    status,
    session_id: `session-${state.id}`,
    destination: "local",
    media_type: state.media_type,
    policy: state.policy,
    draft_mode: state.draft_mode,
    expected_size_bytes: state.expected_size_bytes,
    checksum_sha256: state.checksum_sha256,
    uploaded_bytes: [...state.bytesByPart.values()].reduce((sum, value) => sum + value, 0),
    parts,
    provisional: state.provisional ? transcriptValue(state.provisional, "provisional") : null,
    drafts: [...state.drafts.values()],
    event_cursor: state.cursor,
    stream_url: `/v1/recordings/${state.id}/stream`,
    events_url: `/v1/recordings/${state.id}/events`,
    chunk_url: `/v1/recordings/${state.id}/chunks`,
    finalize_url: `/v1/recordings/${state.id}/finalize`,
  };
}

function appendEvent(state: RecordingState, type: string, data: Record<string, unknown>): void {
  state.cursor += 1;
  const event = { id: state.cursor, type, data };
  state.events.push(event);
  const message = JSON.stringify({
    type: "event",
    id: event.id,
    event_type: event.type,
    data: event.data,
  });
  for (const subscriber of state.subscribers) {
    try {
      subscriber.send(message);
    } catch {
      // Client went away.
    }
  }
}

function allBytes(state: RecordingState): Uint8Array {
  const chunks = [...state.chunks.values()].sort(
    (left, right) =>
      left.streamId - right.streamId ||
      left.channelIndex - right.channelIndex ||
      left.seq - right.seq,
  );
  const total = chunks.reduce((sum, chunk) => sum + chunk.payload.length, 0);
  const output = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    output.set(chunk.payload, offset);
    offset += chunk.payload.length;
  }
  return output;
}

function checksumOf(bytes: Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

function parseUploadFrame(bytes: Uint8Array): {
  streamId: number;
  channelIndex: number;
  seq: number;
  payload: Uint8Array;
  checksum: string;
} {
  if (bytes.byteLength < UPLOAD_HEADER_SIZE) {
    throw Object.assign(new Error("upload frame too short"), { code: "invalid_chunk" });
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const streamId = view.getUint16(0);
  const channelIndex = view.getUint16(2);
  const seq = Number(view.getBigUint64(4));
  const length = view.getUint32(12);
  const checksum = Buffer.from(bytes.slice(16, 48)).toString("hex");
  if (bytes.byteLength - UPLOAD_HEADER_SIZE !== length) {
    throw Object.assign(new Error("upload frame length mismatch"), { code: "invalid_length" });
  }
  const payload = bytes.slice(UPLOAD_HEADER_SIZE);
  if (checksumOf(payload) !== checksum) {
    throw Object.assign(new Error("chunk checksum mismatch"), { code: "checksum_mismatch" });
  }
  return { streamId, channelIndex, seq, payload, checksum };
}

interface AckResult {
  ok: boolean;
  status: number;
  body: Record<string, unknown>;
}

function ingest(state: RecordingState, bytes: Uint8Array): AckResult {
  let frame: ReturnType<typeof parseUploadFrame>;
  try {
    frame = parseUploadFrame(bytes);
  } catch (error) {
    const code = (error as { code?: string }).code ?? "invalid_chunk";
    return { ok: false, status: 400, body: { error: code, code } };
  }
  if (state.finalized) {
    return { ok: false, status: 409, body: { error: "recording is closed" } };
  }
  const partKey = `${frame.streamId}:${frame.channelIndex}`;
  const chunkKey = `${partKey}:${frame.seq}`;
  const existing = state.chunks.get(chunkKey);
  if (existing !== undefined) {
    if (existing.checksum === frame.checksum && existing.payload.length === frame.payload.length) {
      return {
        ok: true,
        status: 200,
        body: {
          type: "chunk_ack",
          stream_id: frame.streamId,
          channel_index: frame.channelIndex,
          sequence_index: frame.seq,
          watermark: state.nextSeq.get(partKey) ?? 0,
          bytes_acked: state.bytesByPart.get(partKey) ?? 0,
        },
      };
    }
    return {
      ok: false,
      status: 409,
      body: { error: "sequence_conflict", code: "sequence_conflict" },
    };
  }
  const expected = state.nextSeq.get(partKey) ?? 0;
  if (frame.seq !== expected) {
    return {
      ok: false,
      status: 409,
      body: {
        error: `expected sequence ${expected}, got ${frame.seq}`,
        code: "sequence_gap",
      },
    };
  }
  state.chunks.set(chunkKey, {
    streamId: frame.streamId,
    channelIndex: frame.channelIndex,
    seq: frame.seq,
    payload: frame.payload,
    checksum: frame.checksum,
  });
  state.nextSeq.set(partKey, expected + 1);
  state.bytesByPart.set(partKey, (state.bytesByPart.get(partKey) ?? 0) + frame.payload.length);
  return {
    ok: true,
    status: 200,
    body: {
      type: "chunk_ack",
      stream_id: frame.streamId,
      channel_index: frame.channelIndex,
      sequence_index: frame.seq,
      watermark: expected + 1,
      bytes_acked: state.bytesByPart.get(partKey) ?? 0,
    },
  };
}

function finalizeRecording(
  state: RecordingState,
  requestedChecksum?: string,
): { ok: boolean; status: number; body: Record<string, unknown> } {
  if (state.finalized) {
    return { ok: true, status: 200, body: { job_ids: [`job-${state.id}`] } };
  }
  const bytes = allBytes(state);
  if (bytes.length === 0) {
    return { ok: false, status: 400, body: { error: "recording has no committed audio" } };
  }
  if (state.expected_size_bytes !== null && bytes.length !== state.expected_size_bytes) {
    return { ok: false, status: 400, body: { error: "uploaded size does not match" } };
  }
  const actual = checksumOf(bytes);
  const expected = requestedChecksum ?? state.checksum_sha256 ?? undefined;
  if (expected !== undefined && actual !== expected) {
    return { ok: false, status: 400, body: { error: "checksum mismatch" } };
  }
  state.checksum_sha256 = actual;
  state.finalized = true;
  state.status = "processing";
  appendEvent(state, "status", { status: "processing" });
  return { ok: true, status: 200, body: { job_ids: [`job-${state.id}`] } };
}

function addTranscript(
  state: RecordingState,
  body: { status?: string; text?: string; stream_id?: number; channel_index?: number },
): Record<string, unknown> {
  const stream = body.stream_id ?? 0;
  const channel = body.channel_index ?? 0;
  const key = `${stream}:${channel}`;
  const text = body.text ?? "";
  if (body.status === "provisional") {
    state.provisional = text;
    const transcript = transcriptValue(text, "provisional");
    appendEvent(state, "transcript", {
      status: "provisional",
      stream_id: stream,
      channel_index: channel,
      transcript,
    });
    return { status: "provisional", transcript };
  }
  for (const entry of state.finalHistory) {
    if (entry.stream === stream && entry.channel === channel && entry.status === "final") {
      entry.status = "superseded";
    }
  }
  const revision =
    state.finalHistory.filter((entry) => entry.stream === stream && entry.channel === channel)
      .length + 1;
  const entry: TranscriptEntry = {
    stream,
    channel,
    revision,
    status: "final",
    text,
    createdAt: isoNow(),
  };
  state.finalHistory.push(entry);
  state.finalCurrent.set(key, entry);
  state.provisional = null;
  state.finalized = true;
  state.status = "ready";
  const transcript = transcriptValue(text, "final");
  appendEvent(state, "transcript", {
    status: "final",
    stream_id: stream,
    channel_index: channel,
    transcript,
  });
  return { status: "final", revision, transcript };
}

function handleDraft(state: RecordingState, draft: any): Record<string, unknown> {
  const draftId = draft.draft_id ?? randomUUID();
  const revision = Number(draft.revision ?? 1);
  const existing = state.drafts.get(draftId);
  if (existing !== undefined && revision <= existing.revision) {
    return { type: "draft_ack", draft_id: draftId, revision, applied: false };
  }
  const stored: DraftRecord = {
    draft_id: draftId,
    revision,
    stream_id: Number(draft.stream_id ?? 0),
    channel_index: Number(draft.channel_index ?? 0),
    start_ms: Number(draft.start_ms ?? 0),
    end_ms: Number(draft.end_ms ?? 0),
    text: String(draft.text ?? ""),
  };
  state.drafts.set(draftId, stored);
  appendEvent(state, "draft", stored as unknown as Record<string, unknown>);
  return { type: "draft_ack", draft_id: draftId, revision, applied: true };
}

function listRecordings(url: URL): Response {
  const limit = Number(url.searchParams.get("limit") ?? 20);
  const cursor = url.searchParams.get("cursor");
  const ordered = [...recordings.values()].sort((a, b) =>
    b.createdAt.localeCompare(a.createdAt) || b.id.localeCompare(a.id),
  );
  let start = 0;
  if (cursor !== null) {
    const index = ordered.findIndex((recording) => recording.id === cursor);
    start = index === -1 ? 0 : index + 1;
  }
  const page = ordered.slice(start, start + limit);
  const next = start + limit < ordered.length ? ordered[start + limit - 1]?.id ?? null : null;
  return Response.json({
    items: page.map((recording) => {
      const value = snapshot(recording);
      return {
        id: value.id,
        source: value.source,
        title: value.title,
        status: value.status,
        created_at: value.created_at,
        parts: (value.parts as Array<Record<string, unknown>>).map((part) => ({
          stream_id: part.stream_id,
          channel_index: part.channel_index,
          status: part.status,
        })),
        event_cursor: value.event_cursor,
      };
    }),
    next_cursor: next,
  });
}

async function handleApi(request: Request, path: string, url: URL, legacyChunkIngest = false): Promise<Response | null> {
  if (path === "/v1/live-tickets" && request.method === "POST") {
    const body = (await request.json().catch(() => ({}))) as Record<string, unknown>;
    return Response.json({
      ticket: "mock-live-ticket",
      url: `/v1/recordings/${String(body.resource_id ?? "")}/stream`,
      operation: String(body.operation ?? "stream"),
      expires_in_seconds: 90,
    });
  }
  if (path === "/v1/models" && request.method === "GET") {
    return Response.json({
      models: [
        {
          id: "test-model",
          name: "Test Model",
          languages: ["en", "fr", "es"],
          detects_language: true,
          files: [{ name: "model.bin", sha256: "0".repeat(64), size_bytes: 4 }],
        },
      ],
    });
  }
  if (path.startsWith("/v1/models/") && request.method === "GET") {
    const parts = path.split("/");
    const modelId = decodeURIComponent(parts[3] ?? "");
    const file = decodeURIComponent(parts.slice(5).join("/"));
    if (parts[4] === "files") {
      if (modelId === "cactus-whistle" && file === "whistle.cact") {
        const modelPath = whistleModelPath();
        if (modelPath === null || !existsSync(modelPath)) {
          return new Response("real Whistle model unavailable", { status: 404 });
        }
        const body = Bun.file(modelPath);
        return new Response(body, {
          status: 200,
          headers: {
            "Content-Type": "application/octet-stream",
            "Content-Length": String(body.size),
          },
        });
      }
      const served = serveOnDeviceModel(modelId, file);
      if (served !== null) return served;
    }
  }
  if (path.startsWith("/v1/models/") && request.method === "GET") {
    const [, , , , ,] = path.split("/");
    return new Response(new Uint8Array([1, 2, 3, 4]), {
      status: 200,
      headers: { "Content-Type": "application/octet-stream" },
    });
  }
  if (path === "/v1/recordings") {
    if (request.method === "POST") {
      const body = (await request.json().catch(() => ({}))) as Record<string, unknown>;
      return Response.json(snapshot(newRecording(body)), { status: 201 });
    }
    if (request.method === "GET") return listRecordings(url);
  }
  if (path.startsWith("/v1/recordings/")) {
    const rest = path.slice("/v1/recordings/".length);
    const [id, sub, ...tail] = rest.split("/");
    if (id === undefined) return null;
    let state = recordings.get(id);
    if (state === undefined && sub === "chunks" && legacyChunkIngest) {
      state = getRecording(id);
    }
    if (sub === undefined && request.method === "GET") {
      if (state === undefined) return Response.json({ error: "recording not found" }, { status: 404 });
      return Response.json(snapshot(state));
    }
    if (sub === undefined && request.method === "DELETE") {
      if (state !== undefined) {
        for (const subscriber of state.subscribers) {
          try {
            subscriber.send(JSON.stringify({ type: "deleted" }));
          } catch {
            // ignore
          }
        }
        recordings.delete(id);
      }
      return new Response(null, { status: 204 });
    }
    if (state === undefined) return Response.json({ error: "recording not found" }, { status: 404 });
    if (sub === "events" && tail.length === 0 && request.method === "GET") {
      // events handling follows
      const after = Number(url.searchParams.get("after") ?? 0);
      const events = state.events.filter((event) => event.id > after);
      return Response.json({
        event_cursor: events.at(-1)?.id ?? after,
        events: events.map((event) => ({ id: event.id, type: event.type, data: event.data })),
      });
    }
    if (sub === "finalize" && request.method === "POST") {
      const body = (await request.json().catch(() => ({}))) as { checksum_sha256?: string };
      const result = finalizeRecording(state, body.checksum_sha256);
      return Response.json(result.body, { status: result.status });
    }
    if (sub === "chunks" && request.method === "POST") {
      const result = ingest(state, new Uint8Array(await request.arrayBuffer()));
      return Response.json(result.body, { status: result.status });
    }
    if (sub === "audio" && request.method === "GET") {
      const bytes = allBytes(state);
      return new Response(bytes, {
        status: 200,
        headers: { "Content-Type": state.media_type },
      });
    }
    if (sub === "transcript" && tail[0] === "revisions" && request.method === "GET") {
      const revisions = state.finalHistory
        .slice()
        .reverse()
        .map((entry) => ({
          stream_id: entry.stream,
          channel_index: entry.channel,
          revision: entry.revision,
          status: entry.status,
          transcript: transcriptValue(entry.text, "final"),
          created_at: entry.createdAt,
        }));
      return Response.json({ revisions });
    }
    if (sub === "transcript" && request.method === "GET") {
      const value = snapshot(state);
      return Response.json({
        recording_id: state.id,
        status: value.status,
        parts: (value.parts as Array<Record<string, unknown>>).map((part) => ({
          stream_id: part.stream_id,
          channel_index: part.channel_index,
          status: part.status,
          revision: part.revision,
          transcript: part.transcript,
        })),
        provisional: value.provisional,
        drafts: value.drafts,
      });
    }
    if (sub === "transcriptions" && request.method === "POST") {
      state.finalized = true;
      state.status = "processing";
      appendEvent(state, "status", { status: "processing" });
      return Response.json({ job_ids: [`job-${state.id}`] });
    }
  }
  if (path.startsWith("/__recordings/")) {
    const rest = path.slice("/__recordings/".length);
    const [id, action] = rest.split("/");
    if (id === undefined) return null;
    const state = recordings.get(id);
    if (state === undefined) return Response.json({ error: "not found" }, { status: 404 });
    if (action === undefined && request.method === "GET") {
      const bytes = allBytes(state);
      return Response.json({
        id,
        bytes: bytes.length,
        chunkCount: state.chunks.size,
        checksum: checksumOf(bytes),
        status: snapshot(state).status,
        snapshot: snapshot(state),
      });
    }
    if (action === "transcript" && request.method === "POST") {
      const body = (await request.json().catch(() => ({}))) as {
        status?: string;
        text?: string;
        stream_id?: number;
        channel_index?: number;
      };
      return Response.json(addTranscript(state, body));
    }
  }
  if (path.startsWith("/__chunks/") && request.method === "GET") {
    const id = path.slice("/__chunks/".length);
    const state = getRecording(id);
    const chunks = [...state.chunks.values()]
      .sort(
        (left, right) =>
          left.streamId - right.streamId ||
          left.channelIndex - right.channelIndex ||
          left.seq - right.seq,
      )
      .map((chunk) => ({
        seq: chunk.seq,
        flags: 0x01,
        payloadLength: chunk.payload.length,
        payloadBase64: Buffer.from(chunk.payload).toString("base64"),
      }));
    const firstPart = state.nextSeq.keys().next().value as string | undefined;
    return Response.json({
      watermark: firstPart === undefined ? 0 : state.nextSeq.get(firstPart) ?? 0,
      chunks,
    });
  }
  if (path === "/__reset" && request.method === "POST") {
    // Every test uses a fresh id; clearing the whole map here would race with
    // parallel workers.
    return new Response("ok", { status: 200 });
  }
  return null;
}

function staticContentType(path: string): string {
  if (path.endsWith(".js") || path.endsWith(".mjs")) return "text/javascript; charset=utf-8";
  if (path.endsWith(".wasm")) return "application/wasm";
  if (path.endsWith(".json")) return "application/json; charset=utf-8";
  if (path.endsWith(".wav")) return "audio/wav";
  return "application/octet-stream";
}

function resolveNodeModule(relative: string): string | null {
  for (const root of [packageRoot, repositoryRoot]) {
    const candidate = resolve(root, "node_modules", relative);
    if (existsSync(candidate)) return candidate;
  }
  const bunDir = resolve(repositoryRoot, "node_modules", ".bun");
  if (relative.startsWith("onnxruntime-web/") && existsSync(bunDir)) {
    const rest = relative.slice("onnxruntime-web/".length);
    for (const entry of readdirSync(bunDir)) {
      if (!entry.startsWith("onnxruntime-web@")) continue;
      const candidate = resolve(bunDir, entry, "node_modules", "onnxruntime-web", rest);
      if (existsSync(candidate)) return candidate;
    }
  }
  return null;
}

function serveNodeModule(urlPath: string): Response | null {
  const relative = urlPath.slice("/node_modules/".length);
  if (relative.length === 0 || relative.startsWith("/") || relative.includes("..")) return null;
  const candidate = resolveNodeModule(relative);
  if (candidate !== null) {
    return new Response(Bun.file(candidate), {
      headers: { "Content-Type": staticContentType(candidate) },
    });
  }
  return null;
}

function serveStatic(urlPath: string): Response {
  if (urlPath.startsWith("/assets/tinyasr/")) {
    const name = decodeURIComponent(urlPath.slice("/assets/tinyasr/".length));
    if (name.includes("/") || name.includes("..") || !name.endsWith(".wasm")) {
      return new Response("not found", { status: 404 });
    }
    const file = resolve(packageRoot, "assets", "tinyasr", name);
    if (!existsSync(file)) return new Response("not found", { status: 404 });
    return new Response(Bun.file(file), {
      headers: { "Content-Type": "application/wasm" },
    });
  }
  if (urlPath.startsWith("/node_modules/")) {
    const moduleResponse = serveNodeModule(urlPath);
    if (moduleResponse !== null) return moduleResponse;
  }
  const staticFiles: Record<string, { path: string; type: string }> = {
    "/": { path: "tests/browser/fixtures/index.html", type: "text/html; charset=utf-8" },
    "/index.html": { path: "tests/browser/fixtures/index.html", type: "text/html; charset=utf-8" },
    "/harness.js": { path: "tests/browser/fixtures/harness.js", type: "text/javascript; charset=utf-8" },
    "/dist/index.js": { path: "dist/index.js", type: "text/javascript; charset=utf-8" },
    "/dist/local-entry.js": { path: "dist/local-entry.js", type: "text/javascript; charset=utf-8" },
    "/dist/tinyasr-worker.js": {
      path: "dist/tinyasr-worker.js",
      type: "text/javascript; charset=utf-8",
    },
    "/dist/opfs-worker.ts": { path: "dist/opfs-worker.ts", type: "text/javascript; charset=utf-8" },
    "/react.html": { path: "tests/browser/fixtures/react.html", type: "text/html; charset=utf-8" },
    "/dist/react-harness.js": { path: "dist/react-harness.js", type: "text/javascript; charset=utf-8" },
    "/dist/sw.js": { path: "dist/sw.js", type: "text/javascript; charset=utf-8" },
    "/sw.js": { path: "dist/sw.js", type: "text/javascript; charset=utf-8" },
    "/speech.wav": { path: "tests/browser/fixtures/speech.wav", type: "audio/wav" },
  };
  const entry = staticFiles[urlPath];
  if (entry === undefined) return new Response("not found", { status: 404 });
  return new Response(Bun.file(resolve(packageRoot, entry.path)), {
    headers: { "Content-Type": entry.type },
  });
}

function withIsolation(response: Response): Response {
  const headers = new Headers(response.headers);
  headers.set("Cross-Origin-Opener-Policy", "same-origin");
  headers.set("Cross-Origin-Embedder-Policy", "require-corp");
  return new Response(response.body, {
    status: response.status,
    statusText: response.statusText,
    headers,
  });
}

function shouldIsolate(url: URL): boolean {
  return !url.pathname.startsWith("/direct-mirror/") && !url.searchParams.has("no-coi");
}

async function routeRequest(request: Request, server: any): Promise<Response | undefined> {
  const url = new URL(request.url);
  const path = url.pathname;
  if (path === "/__health") return new Response("ok");
  if (path.startsWith("/direct-mirror/")) return serveDirectMirror(path);
  if (path.startsWith("/tinyasr-mirror/")) return serveTinyAsrMirror(path);
  if (path.startsWith("/tts-mirror/")) return serveTtsMirror(path);
  if (path === "/__model-available") {
    const modelPath = whistleModelPath();
    return Response.json({
      cactusWhistle: modelPath !== null && existsSync(modelPath),
      moonshineTiny: (() => {
        const dir = onDeviceModelDir("moonshine-tiny");
        return dir !== null && existsSync(resolve(dir, "streaming_config.json"));
      })(),
      moonshineSmall: (() => {
        const dir = onDeviceModelDir("moonshine-small");
        return dir !== null && existsSync(resolve(dir, "streaming_config.json"));
      })(),
      parakeetV3: (() => {
        const dir = onDeviceModelDir("parakeet-v3");
        return dir !== null && existsSync(resolve(dir, "vocab.txt"));
      })(),
    });
  }

  if (path.startsWith("/v1/recordings/") && path.endsWith("/events/stream")) {
    const id = path.slice("/v1/recordings/".length, -"/events/stream".length);
    if (server.upgrade(request, { data: { kind: "events", id } })) return undefined;
    return new Response("upgrade failed", { status: 400 });
  }
  if (path.startsWith("/v1/recordings/") && path.endsWith("/stream")) {
    const id = path.slice("/v1/recordings/".length, -"/stream".length);
    getRecording(id);
    if (server.upgrade(request, { data: { kind: "stream", id } })) return undefined;
    return new Response("upgrade failed", { status: 400 });
  }

  const api = await handleApi(
    request,
    path,
    url,
    path.startsWith("/v1/recordings/") && path.endsWith("/chunks"),
  );
  if (api !== null) return api;
  return serveStatic(path);
}

const server = Bun.serve({
  port: PORT,
  async fetch(request, server) {
    const url = new URL(request.url);
    const response = await routeRequest(request, server);
    if (response === undefined) return undefined;
    return shouldIsolate(url) ? withIsolation(response) : response;
  },
  websocket: {
    open(_ws) {
      // Connections stay pending until the first JSON authentication frame.
    },
    message(ws, message) {
      const data = ws.data as { kind: string; id: string; authenticated?: boolean };
      if (!data.authenticated) {
        let parsed: any = null;
        if (typeof message === "string") {
          try {
            parsed = JSON.parse(message);
          } catch {
            parsed = null;
          }
        }
        const ticket =
          parsed?.type === "authenticate" || parsed?.type === "auth"
            ? parsed?.ticket ?? parsed?.reconnect_token ?? parsed?.token
            : null;
        if (typeof ticket !== "string" || ticket.length === 0) {
          ws.send(JSON.stringify({ type: "error", code: "auth_required", fatal: true }));
          ws.close(4401, "auth_required");
          return;
        }
        data.authenticated = true;
        const state = getRecording(data.id);
        state.subscribers.add(ws);
        ws.send(
          JSON.stringify({
            type: "authenticated",
            reconnect_token: `mock-reconnect-${Date.now()}`,
            expires_in_seconds: 900,
          }),
        );
        ws.send(JSON.stringify({ type: "snapshot", recording: snapshot(state) }));
        return;
      }
      if (data.kind !== "stream") return;
      const state = getRecording(data.id);
      if (typeof message !== "string") {
        const result = ingest(state, message as Uint8Array);
        if (!result.ok) {
          ws.send(
            JSON.stringify({
              type: "error",
              code: String(result.body.code ?? "upload_error"),
              message: String(result.body.error ?? "upload failed"),
              fatal: false,
            }),
          );
        } else {
          ws.send(JSON.stringify(result.body));
        }
        return;
      }
      let parsed: any;
      try {
        parsed = JSON.parse(message);
      } catch {
        ws.send(JSON.stringify({ type: "error", code: "invalid_message" }));
        return;
      }
      if (parsed.type === "draft") {
        ws.send(JSON.stringify(handleDraft(state, parsed.draft ?? {})));
        return;
      }
      if (parsed.type === "finalize" || parsed.type === "close") {
        const result = finalizeRecording(state, parsed.checksum_sha256);
        if (result.ok) ws.send(JSON.stringify({ type: "closed" }));
        else
          ws.send(
            JSON.stringify({
              type: "error",
              code: "finalize_failed",
              message: String(result.body.error),
              fatal: false,
            }),
          );
        return;
      }
      if (parsed.type === "server_transcription") {
        appendEvent(state, "transcription_source", { source: "server" });
        ws.send(JSON.stringify({ type: "transcription_source", source: "server" }));
      }
    },
    close(ws) {
      const data = ws.data as { kind: string; id: string };
      recordings.get(data.id)?.subscribers.delete(ws);
    },
  },
});

void server;
console.log(`[mock-server] listening on http://localhost:${PORT}`);
