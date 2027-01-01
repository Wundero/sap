/**
 * Primary delivery path: WebSocket streaming to the recording stream.
 *
 * Chunks are sent as binary WebSocket frames; the server acknowledges them with
 * JSON `{"type":"ack","watermark":N}` messages. A `{"type":"error","code":"auth_expired"}`
 * message (or a close with code 4401) signals an expired access token.
 */

import type { FetchLike } from "./transport";
import { DeliveryError } from "./types";
import { uploadFrameFromLocalFrame } from "./upload-frame";

/** WebSocket readyState value for an open connection (WHATWG). */
const WS_OPEN = 1;

/** Default initial reconnect backoff, in milliseconds. */
const DEFAULT_BACKOFF_BASE_MS = 1000;
/** Default maximum reconnect backoff, in milliseconds. */
const DEFAULT_BACKOFF_MAX_MS = 30000;
/** Default WebSocket open/close deadline for one connection attempt, in milliseconds. */
const DEFAULT_CONNECT_TIMEOUT_MS = 5000;

/** Server-initiated close code meaning "access token expired". */
const CLOSE_CODE_AUTH_EXPIRED = 4401;

/** Optional knobs for deterministic testing and tuning. */
export interface PrimaryPathOptions {
  /** Sleep used for reconnect backoff. Defaults to a `setTimeout`-based sleep. */
  sleep?: (ms: number) => Promise<void>;
  /** Initial backoff in ms. Default 1000. */
  backoffBaseMs?: number;
  /** Backoff cap in ms. Default 30000. */
  backoffMaxMs?: number;
  /** Deadline in ms for a WebSocket connection attempt to settle. Default 5000. */
  connectTimeoutMs?: number;
  /** HTTP base URL for minting live tickets. Derived from `primaryUrl` by default. */
  httpBaseUrl?: string;
  /** Fetch implementation used for ticket requests. */
  fetch?: FetchLike;
  /** Additional HTTP headers used for ticket requests. */
  getHeaders?: () => Record<string, string> | Promise<Record<string, string>>;
  /** Injectable WebSocket factory (defaults to the global WebSocket). */
  openWebSocket?: (url: string) => WebSocket;
}

/** Default backoff sleep. */
function defaultSleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** Extract the sequence index from a chunk frame's first 4 bytes. */
function frameSequence(frame: ArrayBuffer): number {
  return new DataView(frame).getUint32(0);
}

/** Extract the channel index from a chunk frame (0 for V1 frames). */
function frameChannel(frame: ArrayBuffer): number {
  const view = new DataView(frame);
  if (view.byteLength < 9) return 0;
  if ((view.getUint8(8) & 0x04) === 0) return 0;
  return view.byteLength >= 10 ? view.getUint8(9) : 0;
}

/**
 * Deduplication key for the send queue: `channel * 2^32 + seq`, so frames
 * from different channels never collide while order within a channel and
 * channel 0 before channel 1 is preserved when the queue is flushed.
 */
function frameQueueKey(frame: ArrayBuffer): number {
  return frameChannel(frame) * 4294967296 + frameSequence(frame);
}

/** True when `value` is a non-negative integer. */
function isValidWatermark(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= 0;
}

/**
 * WebSocket delivery to live-gateway (the primary tier).
 *
 * Maintains an auto-reconnect loop with exponential backoff and a deduplicated
 * send queue. Chunks handed to `sendChunk` while disconnected are queued by
 * sequence index and flushed (in order) once the socket opens.
 */
export class PrimaryPath {
  private readonly primaryUrl: string;
  private readonly sessionId: string;
  private readonly onAck: (watermark: number, channel?: number) => void;
  private readonly onError: (error: DeliveryError) => void;
  private readonly onEvent?: (event: Record<string, unknown>) => void;
  private readonly sleep: (ms: number) => Promise<void>;
  private readonly backoffBaseMs: number;
  private readonly backoffMaxMs: number;
  private readonly connectTimeoutMs: number;
  private readonly httpBaseUrl: string;
  private readonly fetchImpl: FetchLike;
  private readonly getHeaders?: () => Record<string, string> | Promise<Record<string, string>>;
  private readonly openWebSocket?: (url: string) => WebSocket;

  private accessToken: string;
  private reconnectToken: string | null = null;
  private ws: WebSocket | null = null;
  private readonly queue = new Map<number, ArrayBuffer>();
  private retryDelayMs: number;
  private autoReconnect = false;
  private stopped = true;
  private reconnectPending = false;
  private generation = 0;
  private retryAfterAttempt = false;
  private connectAttempt: Promise<boolean> | null = null;
  private cancelConnect: (() => void) | null = null;
  private flushing = false;
  private flushRequested = false;

  /**
   * @param primaryUrl live-gateway base URL (e.g. `wss://gateway.example.com`).
   * @param sessionId Live session identifier.
   * @param accessToken Bearer token used as the WebSocket `access_token` query param.
   * @param onAck Called with the server's ack watermark and channel index.
   * @param onError Called with a classified delivery error.
   */
  public constructor(
    primaryUrl: string,
    sessionId: string,
    accessToken: string,
    onAck: (watermark: number, channel?: number) => void,
    onError: (error: DeliveryError) => void,
    options: PrimaryPathOptions = {},
    onEvent?: (event: Record<string, unknown>) => void,
  ) {
    this.primaryUrl = primaryUrl;
    this.sessionId = sessionId;
    this.accessToken = accessToken;
    this.onAck = onAck;
    this.onError = onError;
    this.onEvent = onEvent;
    this.sleep = options.sleep ?? defaultSleep;
    this.backoffBaseMs = options.backoffBaseMs ?? DEFAULT_BACKOFF_BASE_MS;
    this.backoffMaxMs = options.backoffMaxMs ?? DEFAULT_BACKOFF_MAX_MS;
    this.connectTimeoutMs = options.connectTimeoutMs ?? DEFAULT_CONNECT_TIMEOUT_MS;
    this.httpBaseUrl =
      options.httpBaseUrl ?? primaryUrl.replace(/^ws/, "http").replace(/\/$/, "");
    this.fetchImpl = options.fetch ?? globalThis.fetch.bind(globalThis);
    this.getHeaders = options.getHeaders;
    this.openWebSocket = options.openWebSocket;
    this.retryDelayMs = this.backoffBaseMs;
  }

  /**
   * Open (or re-open) the WebSocket and start the auto-reconnect loop.
   *
   * Resolves once the first connection attempt settles — either the socket
   * opened, or the initial attempt failed (the reconnect loop continues in the
   * background either way).
   */
  public connect(): Promise<void> {
    this.stopped = false;
    this.autoReconnect = true;
    this.cancelReconnect();
    if (this.connectAttempt === null) {
      const attempt = this.openOnce();
      this.connectAttempt = attempt.finally(() => {
        this.connectAttempt = null;
      });
      void attempt.then((opened) => {
        if (this.retryAfterAttempt && !this.stopped) {
          this.retryAfterAttempt = false;
          this.retryDelayMs = this.backoffBaseMs;
          void this.connect();
        } else if (!opened && !this.stopped) {
          this.scheduleReconnect();
        }
      });
    }
    return this.connectAttempt.then(() => undefined);
  }

  /**
   * Perform a single connection attempt without scheduling retries.
   *
   * Resolves `true` when the socket opens. On success the connection is adopted
   * into normal auto-reconnect operation; on failure no retry is scheduled (the
   * caller decides whether to try again).
   */
  public probe(): Promise<boolean> {
    this.stopped = false;
    this.autoReconnect = false;
    this.cancelReconnect();
    return this.openOnce().then((opened) => {
      if (opened) this.autoReconnect = true;
      return opened;
    });
  }

  /** Queue a local frame and send it in sequence order when connected. */
  public sendChunk(frame: ArrayBuffer): Promise<void> {
    const key = frameQueueKey(frame);
    this.queue.set(key, frame);
    return this.flushQueue();
  }

  /** Send a JSON control message on the current socket, if connected. */
  public sendControl(value: Record<string, unknown>): boolean {
    const ws = this.ws;
    if (ws === null || ws.readyState !== WS_OPEN) return false;
    try {
      ws.send(JSON.stringify(value));
      return true;
    } catch {
      return false;
    }
  }

  /** Update the access token used for subsequent (re)connections. */
  public setAccessToken(token: string): void {
    this.accessToken = token;
    if (this.connectAttempt !== null) this.retryAfterAttempt = true;
  }

  /** Close the socket, drop the queue, and stop auto-reconnect. */
  public disconnect(): void {
    this.stopped = true;
    this.autoReconnect = false;
    this.cancelReconnect();
    this.queue.clear();
    const cancel = this.cancelConnect;
    this.cancelConnect = null;
    cancel?.();
    this.closeSocket();
  }

  private buildUrl(): string {
    return `${this.primaryUrl}/v1/recordings/${this.sessionId}/stream`;
  }

  private async fetchTicket(): Promise<string | null> {
    try {
      const headers: Record<string, string> = {
        ...(this.getHeaders ? await this.getHeaders() : {}),
        "Content-Type": "application/json",
      };
      if (this.accessToken && headers.Authorization === undefined && headers.authorization === undefined) {
        headers.Authorization = `Bearer ${this.accessToken}`;
      }
      const response = await this.fetchImpl(`${this.httpBaseUrl}/v1/live-tickets`, {
        method: "POST",
        headers,
        body: JSON.stringify({
          resource_kind: "recording",
          resource_id: this.sessionId,
          operation: "stream",
        }),
      });
      if (response.status === 401) {
        this.onError(
          new DeliveryError("primary access token expired", "primary", "auth_expired", true),
        );
        return null;
      }
      if (!response.ok) {
        this.onError(
          new DeliveryError(
            `live ticket request failed with HTTP ${response.status}`,
            "primary",
            "connect_failed",
            response.status >= 500,
          ),
        );
        return null;
      }
      const body = (await response.json()) as Record<string, unknown>;
      return typeof body.ticket === "string" && body.ticket.length > 0 ? body.ticket : null;
    } catch (error) {
      this.onError(
        new DeliveryError(
          `live ticket request failed: ${error instanceof Error ? error.message : String(error)}`,
          "primary",
          "connect_failed",
          true,
        ),
      );
      return null;
    }
  }

  private async openOnce(): Promise<boolean> {
    this.closeSocket();
    let authPayload: string;
    if (this.reconnectToken !== null) {
      authPayload = JSON.stringify({
        type: "authenticate",
        reconnect_token: this.reconnectToken,
      });
    } else {
      const ticket = await this.fetchTicket();
      if (ticket === null || this.stopped) return false;
      authPayload = JSON.stringify({ type: "authenticate", ticket });
    }
    if (this.stopped) return false;
    let ws: WebSocket;
    try {
      ws = this.openWebSocket ? this.openWebSocket(this.buildUrl()) : new WebSocket(this.buildUrl());
    } catch {
      this.onError(
        new DeliveryError("primary websocket construction failed", "primary", "connect_failed", true),
      );
      return false;
    }
    this.ws = ws;

    return new Promise<boolean>((resolve) => {
      let settled = false;
      let timer: ReturnType<typeof setTimeout> | null = null;
      let cancel: (() => void) | null = null;
      const settle = (opened: boolean, timedOut = false): void => {
        if (settled) return;
        settled = true;
        if (this.cancelConnect === cancel) this.cancelConnect = null;
        if (timer !== null) clearTimeout(timer);
        if (timedOut) {
          if (this.ws === ws) this.ws = null;
          ws.onopen = null;
          ws.onmessage = null;
          ws.onerror = null;
          ws.onclose = null;
          try {
            ws.close();
          } catch {
            // Closing during CONNECTING throws; handlers are already detached.
          }
          this.onError(
            new DeliveryError(
              "primary websocket connection timed out",
              "primary",
              "connect_failed",
              true,
            ),
          );
        }
        resolve(opened);
      };
      cancel = () => settle(false);
      this.cancelConnect = cancel;

      timer = setTimeout(() => settle(false, true), this.connectTimeoutMs);
      ws.onopen = () => {
        this.retryDelayMs = this.backoffBaseMs;
        try {
          ws.send(authPayload);
        } catch {
          settle(false);
          return;
        }
        void this.flushQueue();
        settle(true);
      };
      ws.onmessage = (event: MessageEvent) => {
        this.handleMessage(event.data);
      };
      ws.onerror = () => {
        // The subsequent close event carries the failure; handled there.
      };
      ws.onclose = (event: CloseEvent) => {
        // Ignore stale sockets that have already been replaced.
        if (this.ws !== ws) return;
        this.ws = null;
        if (event.code === CLOSE_CODE_AUTH_EXPIRED || event.code === 4403 || event.code === 4429) {
          this.reconnectToken = null;
        }
        const error = classifyClose(event);
        this.onError(error);
        if (!settled) {
          settle(false);
          return;
        }
        if (this.autoReconnect && !this.stopped) this.scheduleReconnect();
      };
    });
  }

  private handleMessage(data: unknown): void {
    if (typeof data !== "string") return;
    let parsed: unknown;
    try {
      parsed = JSON.parse(data);
    } catch {
      return;
    }
    if (typeof parsed !== "object" || parsed === null) return;
    const record = parsed as Record<string, unknown>;
    if (
      (record.type === "ack" || record.type === "chunk_ack") &&
      isValidWatermark(record.watermark)
    ) {
      const rawChannel = record.channel_index ?? record.channel;
      const channel =
        typeof rawChannel === "number" && Number.isInteger(rawChannel) && rawChannel >= 0
          ? rawChannel
          : 0;
      this.onAck(record.watermark, channel);
      return;
    }
    if (record.type === "authenticated") {
      if (typeof record.reconnect_token === "string" && record.reconnect_token.length > 0) {
        this.reconnectToken = record.reconnect_token;
      }
      return;
    }
    if (record.type === "reconnect_token") {
      if (typeof record.reconnect_token === "string" && record.reconnect_token.length > 0) {
        this.reconnectToken = record.reconnect_token;
      }
      return;
    }
    if (
      record.type === "error" &&
      (record.code === "auth_failed" ||
        record.code === "reconnect_expired" ||
        record.code === "reconnect_reused")
    ) {
      this.reconnectToken = null;
      this.onError(new DeliveryError("primary authentication failed", "primary", "auth_expired", true));
      return;
    }
    if (record.type === "error" && record.code === "auth_expired") {
      this.onError(new DeliveryError("primary access token expired", "primary", "auth_expired", true));
      return;
    }
    this.onEvent?.(record);
  }

  private async flushQueue(): Promise<void> {
    const ws = this.ws;
    if (ws === null || ws.readyState !== WS_OPEN) return;
    if (this.flushing) {
      this.flushRequested = true;
      return;
    }
    this.flushing = true;
    try {
      for (;;) {
        const ordered = [...this.queue.entries()].sort((a, b) => a[0] - b[0]);
        const next = ordered[0];
        if (next === undefined || this.ws !== ws || ws.readyState !== WS_OPEN) break;
        const [key, localFrame] = next;
        this.queue.delete(key);
        let wire: ArrayBuffer;
        try {
          wire = await uploadFrameFromLocalFrame(localFrame);
        } catch (error) {
          this.queue.set(key, localFrame);
          this.onError(
            new DeliveryError(
              `could not encode upload frame: ${String(error)}`,
              "primary",
              "send_failed",
              true,
            ),
          );
          break;
        }
        if (this.ws !== ws || ws.readyState !== WS_OPEN) {
          this.queue.set(key, localFrame);
          break;
        }
        try {
          ws.send(wire);
        } catch {
          this.queue.set(key, localFrame);
          break;
        }
      }
    } finally {
      this.flushing = false;
      if (this.flushRequested) {
        this.flushRequested = false;
        void this.flushQueue();
      }
    }
  }

  private closeSocket(): void {
    const ws = this.ws;
    this.ws = null;
    if (ws === null) return;
    try {
      ws.close();
    } catch {
      // Closing during CONNECTING throws; the handlers are already detached.
    }
  }

  private cancelReconnect(): void {
    this.generation += 1;
    this.reconnectPending = false;
  }

  private scheduleReconnect(): void {
    if (this.stopped || this.reconnectPending) return;
    this.reconnectPending = true;
    const gen = this.generation;
    const delay = this.retryDelayMs;
    this.retryDelayMs = Math.min(this.retryDelayMs * 2, this.backoffMaxMs);
    void this.sleep(delay).then(() => {
      this.reconnectPending = false;
      if (this.stopped || gen !== this.generation) return;
      void this.openOnce().then((opened) => {
        if (!opened && !this.stopped) this.scheduleReconnect();
      });
    });
  }
}

/** Classify a WebSocket close event into a {@link DeliveryError}. */
function classifyClose(event: CloseEvent): DeliveryError {
  if (event.code === CLOSE_CODE_AUTH_EXPIRED) {
    return new DeliveryError("primary access token expired", "primary", "auth_expired", true);
  }
  return new DeliveryError(`primary connection closed (code ${event.code})`, "primary", "connect_failed", true);
}
