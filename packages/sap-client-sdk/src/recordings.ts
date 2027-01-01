/** Recording API controllers, durable uploads, and transcript event observation. */

import { DeliveryManager, type DeliveryConfig } from "./delivery";
import { encodeFrame, FRAME_AUDIO } from "./framing";
import { createStorage, frameKey, highestAckedForChannel } from "./opfs-store";
import type { OPFSStore } from "./opfs-store";
import { SdkRequestError, type SdkTransport } from "./transport";
import { LiveRecordingController, type LiveRecordingOptions } from "./live";
import type { DeliveryPath, FallbackState } from "./types";
import { hex, sha256 } from "./upload-frame";
import {
  applyCorrection,
  isCorrectionEvent,
  isTranscript,
  type CorrectionEvent,
  type Transcript,
} from "./transcript";

export type {
  ModelProvenance,
  ModelPurpose,
  ModelStatus,
  TranscriptEchoInfo,
} from "./transcript";

import type { components } from "./api-types";

type Schemas = components["schemas"];

export type TranscriptSpeaker = Schemas["TranscriptSpeaker"];
export type KeytermEntry = Schemas["KeytermEntry"];
export type KeytermMatch = Schemas["KeytermMatch"];
export type FindReplaceEntry = Schemas["FindReplaceEntry"];
export type ChannelSpeakers = Schemas["ChannelSpeakers"];
export type TranscribePolicy = Schemas["TranscribePolicy"];
export type RecordingSource = Schemas["Recording"]["source"];
export type RecordingStatus = Schemas["Recording"]["status"];
export type RecordingPartStatus = Schemas["RecordingPart"]["status"];
export type RecordingPart = Schemas["RecordingPart"];
export type TrackRef = Schemas["TrackRef"];
export type TrackRelationship = Schemas["TrackRelationship"];
export type ClientDraft = Omit<Schemas["DraftAnnotation"], "draft_id" | "revision"> & {
  draft_id?: string | null;
  revision?: number | null;
};
export type RecordingSnapshot = Schemas["Recording"];
export type DelegatedGrantRequest = Schemas["NewGrant"];
export type CreateRecordingRequest = Schemas["CreateRecording"];
export type RecordingSummary = Schemas["RecordingSummary"];
export type RecordingList = Schemas["RecordingPage"];
export type RecordingEvent = Schemas["RecordingEvent"];

export interface RecordingObserverState {
  snapshot: RecordingSnapshot | null;
  /** Latest provisional transcript with durable corrections applied. */
  transcript: Transcript | null;
  cursor: number;
  connected: boolean;
  error: string | null;
}

export type RecordingEventType = "chunk_ack" | "snapshot" | "event" | "closed" | "error";

export interface RecordingMessage {
  type: RecordingEventType | string;
  [key: string]: unknown;
}

export interface RecordingsClientOptions {
  /** Durable storage factory; tests can inject MemoryStore. */
  createStorage?: () => OPFSStore;
}

export class RecordingsClient {
  public constructor(
    private readonly transport: SdkTransport,
    private readonly options: RecordingsClientOptions = {},
  ) {}

  private makeStorage(): OPFSStore {
    return this.options.createStorage?.() ?? createStorage();
  }

  public async create(request: CreateRecordingRequest): Promise<RecordingSnapshot> {
    return this.transport.json<RecordingSnapshot>("/v1/recordings", {
      method: "POST",
      body: JSON.stringify(request),
    });
  }

  public async list(options: { limit?: number; cursor?: string } = {}): Promise<RecordingList> {
    const params = new URLSearchParams();
    if (options.limit !== undefined) params.set("limit", String(options.limit));
    if (options.cursor !== undefined) params.set("cursor", options.cursor);
    const query = params.toString();
    return this.transport.json<RecordingList>(`/v1/recordings${query ? `?${query}` : ""}`);
  }

  public async get(id: string): Promise<RecordingSnapshot> {
    return this.transport.json<RecordingSnapshot>(`/v1/recordings/${encodeURIComponent(id)}`);
  }

  public async delete(id: string): Promise<void> {
    const response = await this.transport.request(`/v1/recordings/${encodeURIComponent(id)}`, {
      method: "DELETE",
    });
    if (!response.ok && response.status !== 404) {
      throw await SdkRequestError.fromResponse(response);
    }
    const storage = this.makeStorage();
    try {
      await storage.init(id);
      await storage.deleteSession();
    } catch {
      // An active worker may still hold the local handle; server deletion won.
    } finally {
      storage.dispose?.();
    }
  }

  public async transcript(
    id: string,
    options: { includeEcho?: boolean } = {},
  ): Promise<unknown> {
    const params = new URLSearchParams();
    if (options.includeEcho) params.set("include_echo", "true");
    const query = params.toString();
    return this.transport.json(
      `/v1/recordings/${encodeURIComponent(id)}/transcript${query ? `?${query}` : ""}`,
    );
  }

  public async revisions(
    id: string,
    part?: { streamId?: number; channelIndex?: number },
  ): Promise<unknown> {
    const params = new URLSearchParams();
    if (part?.streamId !== undefined) params.set("stream_id", String(part.streamId));
    if (part?.channelIndex !== undefined) params.set("channel_index", String(part.channelIndex));
    const query = params.toString();
    return this.transport.json(
      `/v1/recordings/${encodeURIComponent(id)}/transcript/revisions${query ? `?${query}` : ""}`,
    );
  }

  public async retry(id: string, policy?: TranscribePolicy): Promise<unknown> {
    return this.transport.json(`/v1/recordings/${encodeURIComponent(id)}/transcriptions`, {
      method: "POST",
      body: JSON.stringify(policy === undefined ? {} : { policy }),
    });
  }

  public async events(id: string, after = 0): Promise<{ event_cursor: number; events: RecordingEvent[] }> {
    return this.transport.json(
      `/v1/recordings/${encodeURIComponent(id)}/events?after=${encodeURIComponent(String(after))}`,
    );
  }

  public async audio(
    id: string,
    part?: { streamId?: number; channelIndex?: number },
  ): Promise<ArrayBuffer> {
    const params = new URLSearchParams();
    if (part?.streamId !== undefined) params.set("stream_id", String(part.streamId));
    if (part?.channelIndex !== undefined) params.set("channel_index", String(part.channelIndex));
    const query = params.toString();
    const response = await this.transport.request(
      `/v1/recordings/${encodeURIComponent(id)}/audio${query ? `?${query}` : ""}`,
    );
    if (!response.ok) throw await SdkRequestError.fromResponse(response);
    return response.arrayBuffer();
  }

  public async finalize(
    id: string,
    options: { checksumSha256?: string } = {},
  ): Promise<{ job_ids: string[] }> {
    return this.transport.json(`/v1/recordings/${encodeURIComponent(id)}/finalize`, {
      method: "POST",
      body: JSON.stringify(
        options.checksumSha256 ? { checksum_sha256: options.checksumSha256 } : {},
      ),
    });
  }

  public createUploader(
    recordingId: string,
    options: RecordingUploaderOptions,
  ): RecordingUploader {
    return new RecordingUploader(this, recordingId, {
      ...options,
      storage: options.storage ?? this.makeStorage(),
    });
  }

  public observe(id: string, options: { after?: number } = {}): RecordingObserver {
    return new RecordingObserver(this, id, options.after ?? 0);
  }

  public async startLive(options: LiveRecordingOptions = {}): Promise<LiveRecordingController> {
    const controller = new LiveRecordingController(this, options);
    await controller.start();
    return controller;
  }

  public async uploadRecording(
    options: RecordingUploadOptions,
  ): Promise<RecordingSnapshot> {
    const bytes = await readSource(options.source);
    const checksum = options.checksumSha256 ?? hex(await sha256(bytes));
    const snapshot = await this.create({
      source: "upload",
      title: options.title,
      destination: options.destination,
      media_type: options.mediaType ?? "application/octet-stream",
      policy: options.policy,
      draft_mode: options.draftMode,
      expected_size_bytes: bytes.byteLength,
      checksum_sha256: checksum,
      track_relationships: options.trackRelationships,
      grant: options.grant,
    });
    const uploader = this.createUploader(snapshot.id, {
      bytes,
      checksumSha256: checksum,
      chunkSizeBytes: options.chunkSizeBytes,
      fallbackFailureThreshold: options.fallbackFailureThreshold,
      storage: options.storage ?? this.makeStorage(),
      signal: options.signal,
      onProgress: options.onProgress,
    });
    await uploader.start();
    await uploader.finalize();
    uploader.dispose();
    return this.get(snapshot.id);
  }

  /** Internal: transport access for upload/observer controllers. */
  public get sdkTransport(): SdkTransport {
    return this.transport;
  }
}

export interface RecordingObserverSubscription {
  (state: RecordingObserverState): void;
}

export class RecordingObserver {
  private state: RecordingObserverState = {
    snapshot: null,
    transcript: null,
    cursor: 0,
    connected: false,
    error: null,
  };
  private corrections = new Map<string, CorrectionEvent>();
  private readonly listeners = new Set<RecordingObserverSubscription>();
  private socket: WebSocket | null = null;
  private reconnectToken: string | null = null;
  private closed = false;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private refreshPromise: Promise<void> | null = null;
  private refreshRequested = false;

  public constructor(
    private readonly client: RecordingsClient,
    private readonly id: string,
    cursor: number,
  ) {
    this.state.cursor = cursor;
  }

  public getState(): RecordingObserverState {
    return this.state;
  }

  public subscribe(listener: RecordingObserverSubscription): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  public async connect(): Promise<void> {
    this.closed = false;
    await this.refresh();
    if (this.closed) return;
    await this.openSocket();
  }

  public async refresh(): Promise<void> {
    if (this.refreshPromise !== null) {
      this.refreshRequested = true;
      return this.refreshPromise;
    }
    const run = (async () => {
      do {
        this.refreshRequested = false;
        try {
          const snapshot = await this.client.get(this.id);
          let transcript = this.state.transcript;
          if (isTranscript(snapshot.provisional)) {
            transcript = snapshot.provisional;
            for (const correction of this.corrections.values()) {
              transcript = applyCorrection(transcript, correction);
            }
          }
          this.update({
            snapshot,
            transcript,
            cursor: Math.max(this.state.cursor, snapshot.event_cursor),
            error: null,
          });
        } catch (error) {
          this.update({ error: error instanceof Error ? error.message : String(error) });
        }
      } while (this.refreshRequested);
    })();
    this.refreshPromise = run;
    try {
      await run;
    } finally {
      this.refreshPromise = null;
    }
  }

  public close(): void {
    this.closed = true;
    this.reconnectToken = null;
    if (this.reconnectTimer !== null) clearTimeout(this.reconnectTimer);
    this.reconnectTimer = null;
    this.socket?.close();
    this.socket = null;
    this.update({ connected: false });
  }

  private scheduleReconnect(): void {
    if (this.closed || this.reconnectTimer !== null) return;
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      void this.openSocket().catch(() => {
        // openSocket schedules the next attempt on failure.
      });
    }, 1000);
  }

  private async fetchTicket(): Promise<string> {
    const transport = this.client.sdkTransport;
    const headers = await transport.headers({ "Content-Type": "application/json" });
    const response = await transport.fetch(`${transport.baseUrl}/v1/live-tickets`, {
      method: "POST",
      headers,
      body: JSON.stringify({
        resource_kind: "recording",
        resource_id: this.id,
        operation: "events",
      }),
    });
    if (!response.ok) {
      throw new Error(`live ticket request failed with HTTP ${response.status}`);
    }
    const body = (await response.json()) as Record<string, unknown>;
    if (typeof body.ticket !== "string" || body.ticket.length === 0) {
      throw new Error("live ticket response did not include a ticket");
    }
    return body.ticket;
  }

  private async openSocket(): Promise<void> {
    if (this.closed) return;
    let authPayload: string;
    if (this.reconnectToken !== null) {
      authPayload = JSON.stringify({
        type: "authenticate",
        reconnect_token: this.reconnectToken,
      });
    } else {
      let ticket: string;
      try {
        ticket = await this.fetchTicket();
      } catch (error) {
        this.update({ error: error instanceof Error ? error.message : String(error) });
        this.scheduleReconnect();
        throw error;
      }
      authPayload = JSON.stringify({ type: "authenticate", ticket });
    }
    if (this.closed) return;
    const url = `${this.client.sdkTransport.webSocketBaseUrl}/v1/recordings/${encodeURIComponent(this.id)}/events/stream?after=${this.state.cursor}`;
    const socket = this.client.sdkTransport.openWebSocket(url);
    this.socket = socket;
    await new Promise<void>((resolve, reject) => {
      let opened = false;
      socket.onopen = () => {
        opened = true;
        try {
          socket.send(authPayload);
        } catch {
          reject(new Error("recording event authentication failed"));
          return;
        }
        this.update({ connected: true, error: null });
        resolve();
      };
      socket.onmessage = (event) => this.onMessage(event.data);
      socket.onerror = () => {
        this.update({ error: "recording event connection failed" });
        if (!opened) reject(new Error("recording event connection failed"));
      };
      socket.onclose = () => {
        if (this.socket === socket) this.socket = null;
        this.update({ connected: false });
        if (!opened) reject(new Error("recording event connection closed"));
        this.scheduleReconnect();
      };
    });
  }

  private onMessage(data: unknown): void {
    if (typeof data !== "string") return;
    let parsed: RecordingMessage;
    try {
      parsed = JSON.parse(data) as RecordingMessage;
    } catch {
      return;
    }
    if (parsed.type === "authenticated" || parsed.type === "reconnect_token") {
      const token = parsed.reconnect_token;
      if (typeof token === "string" && token.length > 0) this.reconnectToken = token;
      return;
    }
    if (
      parsed.type === "error" &&
      (parsed.code === "auth_failed" ||
        parsed.code === "reconnect_expired" ||
        parsed.code === "reconnect_reused")
    ) {
      this.reconnectToken = null;
      this.update({ error: String(parsed.message ?? parsed.code) });
      return;
    }
    if (parsed.type === "snapshot") {
      const snapshot = (parsed as { recording?: RecordingSnapshot }).recording;
      if (snapshot !== undefined) {
        this.update({
          snapshot,
          cursor: Math.max(this.state.cursor, snapshot.event_cursor),
        });
      }
      return;
    }
    if (parsed.type === "deleted") {
      this.close();
      return;
    }
    if (parsed.type === "event") {
      const id = typeof parsed.id === "number" ? parsed.id : undefined;
      if (id !== undefined) this.update({ cursor: Math.max(this.state.cursor, id) });
      const eventType = parsed.event_type;
      const data = parsed.data;
      if (eventType === "transcript" && typeof data === "object" && data !== null) {
        const transcript = (data as Record<string, unknown>).transcript;
        if (isTranscript(transcript)) this.setTranscript(transcript);
      } else if (eventType === "correction" && isCorrectionEvent(data)) {
        this.applyCorrection(data);
      }
      if (
        eventType === "transcript" ||
        eventType === "status" ||
        eventType === "draft" ||
        eventType === "transcription_source"
      ) {
        void this.refresh();
      }
    }
  }

  private setTranscript(transcript: Transcript): void {
    let next = transcript;
    for (const correction of this.corrections.values()) {
      next = applyCorrection(next, correction);
    }
    this.update({ transcript: next });
  }

  private applyCorrection(correction: CorrectionEvent): void {
    const key = correction.window_id ?? JSON.stringify(correction);
    if (this.corrections.has(key)) return;
    this.corrections.set(key, correction);
    const current = this.state.transcript;
    if (current === null) return;
    this.update({ transcript: applyCorrection(current, correction) });
  }

  private update(patch: Partial<RecordingObserverState>): void {
    this.state = { ...this.state, ...patch };
    for (const listener of this.listeners) listener(this.state);
  }
}

export interface RecordingUploaderOptions {
  source?: Blob | Uint8Array | AsyncIterable<Uint8Array>;
  bytes?: Uint8Array;
  checksumSha256?: string;
  chunkSizeBytes?: number;
  fallbackFailureThreshold?: number;
  storage?: OPFSStore;
  signal?: AbortSignal;
  onProgress?: (state: RecordingUploadState) => void;
}

export interface RecordingUploadOptions {
  source: Blob | Uint8Array | AsyncIterable<Uint8Array>;
  title?: string;
  destination?: string;
  mediaType?: string;
  policy?: TranscribePolicy;
  draftMode?: "server" | "client";
  trackRelationships?: TrackRelationship[];
  grant?: DelegatedGrantRequest;
  checksumSha256?: string;
  chunkSizeBytes?: number;
  fallbackFailureThreshold?: number;
  storage?: OPFSStore;
  signal?: AbortSignal;
  onProgress?: (state: RecordingUploadState) => void;
}

export interface RecordingUploadState {
  status: "idle" | "uploading" | "finalizing" | "done" | "error";
  uploadedBytes: number;
  totalBytes: number;
  pendingChunks: number;
  path: DeliveryPath;
  error: string | null;
  checksumSha256: string | null;
}

/** Durable, checksummed, resumable upload over the shared WebSocket/HTTP transport. */
export class RecordingUploader {
  private readonly listeners = new Set<(state: RecordingUploadState) => void>();
  private state: RecordingUploadState = {
    status: "idle",
    uploadedBytes: 0,
    totalBytes: 0,
    pendingChunks: 0,
    path: "primary",
    error: null,
    checksumSha256: null,
  };
  private readonly chunkSize: number;
  private manager: DeliveryManager | null = null;
  private storage: OPFSStore;
  private bytes: Uint8Array | null = null;
  private lastSequence = -1;
  private readonly controls = new Map<string, Record<string, unknown>>();
  private controlTimer: ReturnType<typeof setTimeout> | null = null;
  private aborted = false;
  private storageReleased = false;
  private readonly abortHandler: () => void;

  public constructor(
    private readonly client: RecordingsClient,
    private readonly recordingId: string,
    private readonly options: RecordingUploaderOptions,
  ) {
    this.chunkSize = Math.max(1024, options.chunkSizeBytes ?? 256 * 1024);
    this.storage = options.storage ?? createStorage();
    this.bytes = options.bytes ?? null;
    this.abortHandler = () => {
      this.aborted = true;
      this.clearControlTimer();
      this.controls.clear();
      if (this.manager !== null) {
        this.manager.abort();
        this.manager = null;
      }
      void this.releaseStorage();
    };
    if (options.signal?.aborted === true) {
      this.aborted = true;
    } else {
      options.signal?.addEventListener("abort", this.abortHandler, { once: true });
    }
  }

  public getState(): RecordingUploadState {
    return this.state;
  }

  public subscribe(listener: (state: RecordingUploadState) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  public async start(): Promise<void> {
    this.throwIfAborted();
    const bytes = this.bytes ?? (await readSource(this.options.source));
    this.bytes = bytes;
    this.throwIfAborted();
    const checksum = this.options.checksumSha256 ?? hex(await sha256(bytes));
    this.throwIfAborted();
    this.update({ status: "uploading", totalBytes: bytes.byteLength, checksumSha256: checksum });
    await this.storage.init(this.recordingId);
    this.throwIfAborted();
    const persisted = await this.storage.getState();
    this.throwIfAborted();
    const totalChunks = Math.ceil(bytes.byteLength / this.chunkSize);
    const present = new Set<number>(persisted.pendingChunks.map((chunk) => chunk.seq));
    for (let seq = 0; seq <= persisted.highestAckedSequence; seq++) present.add(seq);
    for (let sequence = 0; sequence < totalChunks; sequence++) {
      this.throwIfAborted();
      if (present.has(sequence)) continue;
      const offset = sequence * this.chunkSize;
      const payload = bytes.slice(offset, Math.min(offset + this.chunkSize, bytes.byteLength));
      const frame = encodeFrame(sequence, payload.buffer.slice(0), FRAME_AUDIO, 0);
      await this.storage.appendChunk(frame, frameKey(0, sequence));
      this.throwIfAborted();
    }
    this.lastSequence = Math.max(persisted.highestAckedSequence, totalChunks - 1);
    const token = (await this.client.sdkTransport.config.credentials?.getAccessToken?.()) ?? "";
    this.throwIfAborted();
    const config: DeliveryConfig = {
      sessionId: this.recordingId,
      accessToken: token,
      primaryUrl: this.client.sdkTransport.webSocketBaseUrl,
      fallbackUrl: this.client.sdkTransport.baseUrl,
      fallbackFailureThreshold: this.options.fallbackFailureThreshold,
      opfsStore: this.storage,
      fetch: this.client.sdkTransport.fetch.bind(this.client.sdkTransport),
      getHeaders: () => this.client.sdkTransport.headers(),
      openWebSocket: (url) => this.client.sdkTransport.openWebSocket(url),
      refreshAccessToken: this.client.sdkTransport.config.credentials?.refresh
        ? async () => {
            const credentials = this.client.sdkTransport.config.credentials!;
            const refreshed = await credentials.refresh!();
            if (refreshed) return refreshed;
            return (await credentials.getAccessToken?.()) ?? "";
          }
        : undefined,
      onAck: () => {
        if (!this.aborted && !this.storageReleased) {
          void this.refreshProgress().catch(() => undefined);
        }
      },
      onPathChanged: (path) => this.update({ path }),
      onError: (error) => this.update({ error: error.message }),
    };
    const manager = new DeliveryManager(config);
    this.manager = manager;
    this.throwIfAborted();
    await manager.start();
    this.throwIfAborted();
    this.flushControls();
    await this.waitUntilAcknowledged();
  }

  public async finalize(): Promise<void> {
    this.throwIfAborted();
    this.update({ status: "finalizing" });
    try {
      await this.client.finalize(this.recordingId, {
        checksumSha256: this.state.checksumSha256 ?? this.options.checksumSha256,
      });
      this.throwIfAborted();
      await this.manager?.stop();
      this.manager = null;
      this.clearControlTimer();
      this.controls.clear();
      this.removeAbortListener();
      await this.releaseStorage();
      this.update({ status: "done", pendingChunks: 0 });
    } catch (error) {
      this.update({
        status: "error",
        error: error instanceof Error ? error.message : String(error),
      });
      throw error;
    }
  }

  /** Submit a client draft over the primary socket, queueing while disconnected. */
  public sendDraft(draft: ClientDraft): boolean {
    const key = `draft:${draft.draft_id ?? `${draft.stream_id}:${draft.channel_index}:${draft.start_ms}:${draft.end_ms}`}`;
    return this.sendOrQueue({ type: "draft", draft }, key);
  }

  /** Ask the server to take over live transcription after a local-model failure. */
  public requestServerTranscription(): boolean {
    return this.sendOrQueue(
      { type: "server_transcription" },
      "control:server_transcription",
    );
  }

  private sendOrQueue(message: Record<string, unknown>, key: string): boolean {
    if (this.manager?.sendControl(message) === true) return true;
    this.controls.set(key, message);
    this.scheduleControlFlush();
    return false;
  }

  private scheduleControlFlush(): void {
    if (this.controlTimer !== null) return;
    this.controlTimer = setTimeout(() => {
      this.controlTimer = null;
      this.flushControls();
    }, 250);
  }

  private flushControls(): void {
    if (this.manager === null || this.controls.size === 0) return;
    for (const [key, message] of this.controls) {
      if (this.manager.sendControl(message)) this.controls.delete(key);
    }
    if (this.controls.size > 0) this.scheduleControlFlush();
  }

  private clearControlTimer(): void {
    if (this.controlTimer !== null) clearTimeout(this.controlTimer);
    this.controlTimer = null;
  }

  public dispose(): void {
    this.aborted = true;
    this.removeAbortListener();
    this.clearControlTimer();
    this.controls.clear();
    if (this.manager !== null) {
      this.manager.abort();
      this.manager = null;
    }
    void this.releaseStorage();
  }

  private throwIfAborted(): void {
    if (this.aborted || this.options.signal?.aborted === true) {
      this.aborted = true;
      this.removeAbortListener();
      this.clearControlTimer();
      this.controls.clear();
      if (this.manager !== null) {
        this.manager.abort();
        this.manager = null;
      }
      void this.releaseStorage();
      throw new DOMException("upload aborted", "AbortError");
    }
  }

  private removeAbortListener(): void {
    this.options.signal?.removeEventListener("abort", this.abortHandler);
  }

  private async releaseStorage(): Promise<void> {
    if (this.storageReleased) return;
    this.storageReleased = true;
    try {
      await this.storage.deleteSession();
    } catch {
      // Best-effort local cleanup after abort/dispose.
    }
    this.storage.dispose?.();
  }

  private async waitUntilAcknowledged(): Promise<void> {
    for (;;) {
      this.throwIfAborted();
      let state;
      try {
        state = await this.storage.getState();
      } catch (error) {
        this.throwIfAborted();
        throw error;
      }
      this.throwIfAborted();
      const highest = highestAckedForChannel(state, 0);
      await this.refreshProgress();
      this.throwIfAborted();
      if (state.pendingChunks.length === 0 && highest >= this.lastSequence) return;
      await new Promise((resolve) => setTimeout(resolve, 30));
    }
  }

  private async refreshProgress(): Promise<void> {
    const state = await this.storage.getState();
    const highest = highestAckedForChannel(state, 0);
    const uploaded = Math.min(this.state.totalBytes, (highest + 1) * this.chunkSize);
    const delivery: FallbackState = this.manager?.getState() ?? {
      consecutiveFailures: 0,
      activePath: this.state.path,
      pendingChunkCount: state.pendingChunks.length,
      highestAckedSequence: highest,
    };
    this.update({
      uploadedBytes: uploaded,
      pendingChunks: state.pendingChunks.length,
      path: delivery.activePath,
    });
  }

  private update(patch: Partial<RecordingUploadState>): void {
    this.state = { ...this.state, ...patch };
    for (const listener of this.listeners) listener(this.state);
    this.options.onProgress?.(this.state);
  }
}

async function readSource(
  source: Blob | Uint8Array | AsyncIterable<Uint8Array> | undefined,
): Promise<Uint8Array> {
  if (source === undefined) {
    throw new Error("an upload source or bytes is required");
  }
  if (source instanceof Uint8Array) {
    return source.slice();
  }
  if (source instanceof Blob) {
    return new Uint8Array(await source.arrayBuffer());
  }
  const chunks: Uint8Array[] = [];
  let length = 0;
  for await (const chunk of source) {
    chunks.push(chunk.slice());
    length += chunk.byteLength;
  }
  const output = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) {
    output.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return output;
}
