/**
 * Fallback delivery path: HTTP POST to the recording chunk endpoint.
 *
 * Chunks are POSTed one frame per request with Bearer auth. A `200` response
 * carries `{"ack":true,"watermark":N}`; non-2xx responses and network errors are
 * retried with exponential backoff (this is the last delivery tier — there is no
 * further fallback).
 */

import type { FetchLike } from "./transport";
import { DeliveryError } from "./types";
import { uploadFrameFromLocalFrame } from "./upload-frame";

/** Default initial retry backoff, in milliseconds. */
const DEFAULT_BACKOFF_BASE_MS = 1000;
/** Default maximum retry backoff, in milliseconds. */
const DEFAULT_BACKOFF_MAX_MS = 30000;

/** Optional knobs for deterministic testing and tuning. */
export interface FallbackPathOptions {
  /** Sleep used for retry backoff. Defaults to a `setTimeout`-based sleep. */
  sleep?: (ms: number) => Promise<void>;
  /** Initial backoff in ms. Default 1000. */
  backoffBaseMs?: number;
  /** Backoff cap in ms. Default 30000. */
  backoffMaxMs?: number;
  /** Injectable fetch implementation (defaults to global fetch). */
  fetch?: FetchLike;
  /** Additional request headers sourced from the shared transport seam. */
  getHeaders?: () => Record<string, string> | Promise<Record<string, string>>;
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

/** In-flight tracking key: `channel * 2^32 + seq` (channels never collide). */
function frameInFlightKey(frame: ArrayBuffer): number {
  return frameChannel(frame) * 4294967296 + frameSequence(frame);
}

/** True when `value` is a non-negative integer. */
function isValidWatermark(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= 0;
}

/** Parsed fallback ack: watermark plus optional channel index (0 when absent). */
interface ParsedAck {
  watermark: number;
  channel: number;
}

/** Parse a `200` ack body, returning `null` when unparseable. */
function parseAck(value: unknown): ParsedAck | null {
  if (typeof value !== "object" || value === null) return null;
  const record = value as Record<string, unknown>;
  if (record.ack !== true && record.type !== "chunk_ack") return null;
  if (!isValidWatermark(record.watermark)) return null;
  const rawChannel = record.channel_index ?? record.channel;
  const channel =
    typeof rawChannel === "number" && Number.isInteger(rawChannel) && rawChannel >= 0
      ? rawChannel
      : 0;
  return { watermark: record.watermark, channel };
}

/**
 * HTTP delivery to fallback-ingest (the fallback tier).
 *
 * Retries failed chunks with exponential backoff. In-flight chunks are tracked
 * by sequence index so a chunk already being retried is never sent twice.
 */
export class FallbackPath {
  private readonly fallbackUrl: string;
  private readonly sessionId: string;
  private readonly onAck: (watermark: number, channel?: number) => void;
  private readonly onError: (error: DeliveryError) => void;
  private readonly sleep: (ms: number) => Promise<void>;
  private readonly backoffBaseMs: number;
  private readonly backoffMaxMs: number;
  private readonly fetchImpl: FetchLike;
  private readonly getHeaders?: () => Record<string, string> | Promise<Record<string, string>>;

  private accessToken: string;
  private retryDelayMs: number;
  private readonly inFlight = new Map<number, ArrayBuffer>();
  private readonly retryScheduled = new Set<number>();
  private closed = false;

  /**
   * @param fallbackUrl HTTP base URL for recording chunk uploads.
   * @param sessionId Live session identifier.
   * @param accessToken Bearer token.
   * @param onAck Called with the server's ack watermark and channel index.
   * @param onError Called with a classified delivery error.
   */
  public constructor(
    fallbackUrl: string,
    sessionId: string,
    accessToken: string,
    onAck: (watermark: number, channel?: number) => void,
    onError: (error: DeliveryError) => void,
    options: FallbackPathOptions = {},
  ) {
    this.fallbackUrl = fallbackUrl;
    this.sessionId = sessionId;
    this.accessToken = accessToken;
    this.onAck = onAck;
    this.onError = onError;
    this.sleep = options.sleep ?? defaultSleep;
    this.backoffBaseMs = options.backoffBaseMs ?? DEFAULT_BACKOFF_BASE_MS;
    this.backoffMaxMs = options.backoffMaxMs ?? DEFAULT_BACKOFF_MAX_MS;
    this.fetchImpl = options.fetch ?? globalThis.fetch.bind(globalThis);
    this.getHeaders = options.getHeaders;
    this.retryDelayMs = this.backoffBaseMs;
  }

  /** Deliver one chunk; retries happen in the background after first send. */
  public sendChunk(frame: ArrayBuffer): Promise<void> {
    if (this.closed) return Promise.resolve();
    const key = frameInFlightKey(frame);
    if (this.inFlight.has(key)) return Promise.resolve();
    this.inFlight.set(key, frame);
    return uploadFrameFromLocalFrame(frame)
      .then((wire) => this.attempt(wire, key))
      .catch(() => {
        this.inFlight.delete(key);
        this.onError(
          new DeliveryError("could not encode upload frame", "fallback", "send_failed", true),
        );
      });
  }

  /** Update the access token used for subsequent requests. */
  public setAccessToken(token: string): void {
    this.accessToken = token;
  }

  /** Stop all in-flight work and cancel pending retries. Idempotent. */
  public close(): void {
    this.closed = true;
    this.inFlight.clear();
    this.retryScheduled.clear();
  }

  private buildUrl(): string {
    return `${this.fallbackUrl}/v1/recordings/${this.sessionId}/chunks`;
  }

  private async attempt(frame: ArrayBuffer, key: number): Promise<void> {
    if (this.closed) return;
    try {
      const headers = new Headers(this.getHeaders ? await this.getHeaders() : undefined);
      if (this.closed) return;
      if (this.accessToken.length > 0) {
        headers.set("Authorization", `Bearer ${this.accessToken}`);
      }
      headers.set("Content-Type", "application/octet-stream");
      const merged: Record<string, string> = {};
      for (const [key, value] of headers) {
        merged[key === "authorization" ? "Authorization" : key === "content-type" ? "Content-Type" : key] =
          value;
      }
      const response = await this.fetchImpl(this.buildUrl(), {
        method: "POST",
        headers: merged,
        body: frame,
      });
      if (response.status === 401) {
        this.onError(new DeliveryError("fallback access token expired", "fallback", "auth_expired", true));
        this.scheduleRetry(frame, key);
        return;
      }
      if (!response.ok) {
        this.onError(
          new DeliveryError(`fallback ingest returned HTTP ${response.status}`, "fallback", "server_error", true),
        );
        this.scheduleRetry(frame, key);
        return;
      }
      const body: unknown = await response.json();
      const ack = parseAck(body);
      if (ack === null) {
        this.onError(new DeliveryError("fallback ingest returned an unparseable ack", "fallback", "send_failed", true));
        this.scheduleRetry(frame, key);
        return;
      }
      this.inFlight.delete(key);
      this.retryDelayMs = this.backoffBaseMs;
      this.onAck(ack.watermark, ack.channel);
    } catch {
      this.onError(new DeliveryError("fallback ingest unreachable", "fallback", "send_failed", true));
      this.scheduleRetry(frame, key);
    }
  }

  private scheduleRetry(frame: ArrayBuffer, key: number): void {
    if (this.retryScheduled.has(key)) return;
    this.retryScheduled.add(key);
    const delay = this.retryDelayMs;
    this.retryDelayMs = Math.min(this.retryDelayMs * 2, this.backoffMaxMs);
    void this.sleep(delay).then(() => {
      this.retryScheduled.delete(key);
      if (this.closed || !this.inFlight.has(key)) return;
      void this.attempt(frame, key);
    });
  }
}
