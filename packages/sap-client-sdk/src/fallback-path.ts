/**
 * Fallback delivery path: HTTP POST to fallback-ingest.
 *
 * Chunks are POSTed one frame per request with Bearer auth. A `200` response
 * carries `{"ack":true,"watermark":N}`; non-2xx responses and network errors are
 * retried with exponential backoff (this is the last delivery tier — there is no
 * further fallback).
 */

import { DeliveryError } from "./types";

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
}

/** Default backoff sleep. */
function defaultSleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** Extract the sequence index from a chunk frame's first 4 bytes. */
function frameSequence(frame: ArrayBuffer): number {
  return new DataView(frame).getUint32(0);
}

/** True when `value` is a non-negative integer. */
function isValidWatermark(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= 0;
}

/** Parse a `200` ack body, returning the watermark or `null` when unparseable. */
function parseAckWatermark(value: unknown): number | null {
  if (typeof value !== "object" || value === null) return null;
  const record = value as Record<string, unknown>;
  if (record.ack !== true) return null;
  return isValidWatermark(record.watermark) ? record.watermark : null;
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
  private readonly onAck: (watermark: number) => void;
  private readonly onError: (error: DeliveryError) => void;
  private readonly sleep: (ms: number) => Promise<void>;
  private readonly backoffBaseMs: number;
  private readonly backoffMaxMs: number;

  private accessToken: string;
  private retryDelayMs: number;
  private readonly inFlight = new Map<number, ArrayBuffer>();
  private readonly retryScheduled = new Set<number>();
  private closed = false;

  /**
   * @param fallbackUrl fallback-ingest base URL (e.g. `https://fallback.example.com`).
   * @param sessionId Live session identifier.
   * @param accessToken Bearer token.
   * @param onAck Called with the server's ack watermark.
   * @param onError Called with a classified delivery error.
   */
  public constructor(
    fallbackUrl: string,
    sessionId: string,
    accessToken: string,
    onAck: (watermark: number) => void,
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
    this.retryDelayMs = this.backoffBaseMs;
  }

  /** Deliver one chunk; returns immediately (retries happen in the background). */
  public sendChunk(frame: ArrayBuffer): Promise<void> {
    const seq = frameSequence(frame);
    if (this.inFlight.has(seq)) return Promise.resolve();
    this.inFlight.set(seq, frame);
    return this.attempt(frame, seq);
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
    return `${this.fallbackUrl}/v1/fallback-ingest/${this.sessionId}/chunks`;
  }

  private async attempt(frame: ArrayBuffer, seq: number): Promise<void> {
    try {
      const response = await fetch(this.buildUrl(), {
        method: "POST",
        headers: {
          Authorization: `Bearer ${this.accessToken}`,
          "Content-Type": "application/octet-stream",
        },
        body: frame,
      });
      if (response.status === 401) {
        this.onError(new DeliveryError("fallback access token expired", "fallback", "auth_expired", true));
        this.scheduleRetry(frame, seq);
        return;
      }
      if (!response.ok) {
        this.onError(
          new DeliveryError(`fallback ingest returned HTTP ${response.status}`, "fallback", "server_error", true),
        );
        this.scheduleRetry(frame, seq);
        return;
      }
      const body: unknown = await response.json();
      const watermark = parseAckWatermark(body);
      if (watermark === null) {
        this.onError(new DeliveryError("fallback ingest returned an unparseable ack", "fallback", "send_failed", true));
        this.scheduleRetry(frame, seq);
        return;
      }
      this.inFlight.delete(seq);
      this.retryDelayMs = this.backoffBaseMs;
      this.onAck(watermark);
    } catch {
      this.onError(new DeliveryError("fallback ingest unreachable", "fallback", "send_failed", true));
      this.scheduleRetry(frame, seq);
    }
  }

  private scheduleRetry(frame: ArrayBuffer, seq: number): void {
    if (this.retryScheduled.has(seq)) return;
    this.retryScheduled.add(seq);
    const delay = this.retryDelayMs;
    this.retryDelayMs = Math.min(this.retryDelayMs * 2, this.backoffMaxMs);
    void this.sleep(delay).then(() => {
      this.retryScheduled.delete(seq);
      if (this.closed || !this.inFlight.has(seq)) return;
      void this.attempt(frame, seq);
    });
  }
}
