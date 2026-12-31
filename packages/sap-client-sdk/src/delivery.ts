/**
 * Dual-path delivery orchestration: WebSocket primary + HTTP fallback.
 *
 * `DeliveryManager` owns the delivery state machine:
 *
 * - `PRIMARY` (active / reconnecting): chunks stream over the live-gateway
 *   WebSocket. Consecutive failures below the threshold just retry with backoff.
 * - `FALLBACK`: entered when the primary failure count reaches the threshold or
 *   the optional `shouldFallback` predicate returns true. While on fallback, a
 *   periodic one-shot primary probe runs; on success the manager switches back.
 *
 * Both paths read from the same `OPFSStore`; sequence-indexed acks make
 * dual-path delivery safe (duplicate chunks are idempotent server-side).
 */

import type { FetchLike } from "./transport";
import type { DeliveryPath, FallbackState } from "./types";
import { DeliveryError } from "./types";
import type { OPFSStore } from "./opfs-store";
import { FallbackPath } from "./fallback-path";
import { PrimaryPath } from "./primary-path";

/** Default consecutive primary failures before switching to fallback. */
const DEFAULT_FALLBACK_THRESHOLD = 10;
/** Default interval between primary health probes while on fallback, in ms. */
const DEFAULT_RECOVERY_INTERVAL_MS = 30000;
/** Default deadline for `stop()` to wait for pending chunks to drain, in ms. */
const DEFAULT_STOP_DEADLINE_MS = 30000;
/** Flush-loop polling interval while chunks are pending, in ms. */
const FLUSH_POLL_INTERVAL_MS = 100;
/** Poll interval used by `stop()` while waiting for the store to drain, in ms. */
const STOP_POLL_INTERVAL_MS = 25;

/** Configuration for {@link DeliveryManager}. */
export interface DeliveryConfig {
  /** Live session identifier. */
  sessionId: string;
  /** Access token for authentication. */
  accessToken: string;
  /** live-gateway WebSocket base URL (e.g. `wss://gateway.example.com`). */
  primaryUrl: string;
  /** fallback-ingest HTTP base URL (e.g. `https://fallback.example.com`). */
  fallbackUrl: string;
  /** Consecutive primary failures before switching to fallback. Default 10. */
  fallbackFailureThreshold?: number;
  /** Custom predicate deciding when to fall back. Overrides the threshold. */
  shouldFallback?: (state: FallbackState) => boolean;
  /** Interval (ms) between primary health probes while on fallback. Default 30000. */
  primaryRecoveryIntervalMs?: number;
  /** Called on auth expiry; returns a fresh access token. */
  refreshAccessToken?: () => Promise<string>;
  /** The durable chunk store shared by both paths. */
  opfsStore: OPFSStore;
  /** Injectable fetch implementation used for ticket minting and fallback. */
  fetch?: FetchLike;
  /** Additional fallback headers sourced from the shared transport seam. */
  getHeaders?: () => Record<string, string> | Promise<Record<string, string>>;
  /** Injectable WebSocket factory for the primary path. */
  openWebSocket?: (url: string) => WebSocket;
  /**
   * Called after each ack is applied to the store. `channel` is the acked
   * stream's channel index (0 when the server omits it — single-channel
   * behavior).
   */
  onAck?: (watermark: number, channel?: number) => void;
  /** Called when the active delivery path changes. */
  onPathChanged?: (path: DeliveryPath) => void;
  /** Called on delivery errors (after auth handling). */
  onError?: (error: DeliveryError) => void;
  /** Called for JSON events received on the primary WebSocket. */
  onEvent?: (event: Record<string, unknown>) => void;
}

/** Optional knobs for deterministic testing and tuning. */
export interface DeliveryManagerOptions {
  /** Sleep used for backoff waits. Defaults to a `setTimeout`-based sleep. */
  sleep?: (ms: number) => Promise<void>;
  /** Deadline for `stop()` to wait for the store to drain, in ms. Default 30000. */
  stopFlushDeadlineMs?: number;
}

/** Default backoff sleep. */
function defaultSleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** A `setTimeout`-backed delay (not overridden by the injected test sleep). */
function realDelay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/**
 * Orchestrates chunk delivery across the primary (WebSocket) and fallback
 * (HTTP) paths, driven by a single OPFS-backed queue.
 */
export class DeliveryManager {
  private readonly config: DeliveryConfig;
  private readonly sleep: (ms: number) => Promise<void>;
  private readonly stopFlushDeadlineMs: number;

  private currentToken: string;
  private primary: PrimaryPath | null = null;
  private fallback: FallbackPath | null = null;
  private activePath: DeliveryPath = "primary";
  private consecutiveFailures = 0;
  private pendingCount = 0;
  private highestAckedSequence = -1;
  private started = false;
  private stopped = false;
  private aborted = false;
  private flushInFlight = false;
  private flushRequested = false;
  private flushTimer: ReturnType<typeof setTimeout> | null = null;
  private recoveryTimer: ReturnType<typeof setTimeout> | null = null;

  public constructor(config: DeliveryConfig, options: DeliveryManagerOptions = {}) {
    this.config = config;
    this.sleep = options.sleep ?? defaultSleep;
    this.stopFlushDeadlineMs = options.stopFlushDeadlineMs ?? DEFAULT_STOP_DEADLINE_MS;
    this.currentToken = config.accessToken;
  }

  /** Initialize the store, connect the primary path, and start the flush loop. */
  public async start(): Promise<void> {
    if (this.started || this.aborted || this.stopped) return;
    const store = this.config.opfsStore;
    await store.init(this.config.sessionId);
    if (this.aborted) return;
    const state = await store.getState();
    if (this.aborted) return;
    this.highestAckedSequence = state.highestAckedSequence;
    this.pendingCount = state.pendingChunks.length;

    this.primary = new PrimaryPath(
      this.config.primaryUrl,
      this.config.sessionId,
      this.currentToken,
      (watermark, channel) => this.handleAck(watermark, channel),
      (error) => this.handlePrimaryError(error),
      {
        sleep: this.sleep,
        fetch: this.config.fetch,
        getHeaders: this.config.getHeaders,
        httpBaseUrl: this.config.fallbackUrl,
        openWebSocket: this.config.openWebSocket,
      },
      (event) => this.config.onEvent?.(event),
    );
    this.fallback = new FallbackPath(
      this.config.fallbackUrl,
      this.config.sessionId,
      this.currentToken,
      (watermark, channel) => this.handleAck(watermark, channel),
      (error) => this.handleFallbackError(error),
      {
        sleep: this.sleep,
        fetch: this.config.fetch,
        getHeaders: this.config.getHeaders,
      },
    );

    this.activePath = "primary";
    await store.updateState({ deliveryPath: "primary" });
    if (this.aborted) return;
    this.started = true;
    await this.primary.connect();
    if (this.aborted) {
      this.primary?.disconnect();
      this.fallback?.close();
      return;
    }
    this.requestFlush();
  }

  /** Flush remaining chunks (with a deadline), then disconnect the active path. */
  public async stop(): Promise<void> {
    if (this.stopped || this.aborted) return;
    this.stopped = true;
    this.clearFlushTimer();
    this.clearRecoveryTimer();
    if (!this.started) return;
    await this.flushLoop();
    await this.waitForDrain();
    if (this.primary !== null) this.primary.disconnect();
    if (this.fallback !== null) this.fallback.close();
  }

  /** Disconnect immediately without flushing pending chunks or waiting to drain. */
  public abort(): void {
    if (this.aborted) return;
    this.aborted = true;
    this.stopped = true;
    this.clearFlushTimer();
    this.clearRecoveryTimer();
    this.primary?.disconnect();
    this.fallback?.close();
  }

  /** Signal that a new chunk has been appended to the store (wakes the flush loop). */
  public notifyChunkQueued(): void {
    if (!this.started || this.stopped) return;
    this.pendingCount += 1;
    this.requestFlush();
  }

  /** Send a control message through the active WebSocket when available. */
  public sendControl(value: Record<string, unknown>): boolean {
    if (!this.started || this.stopped || this.primary === null) return false;
    return this.primary.sendControl(value);
  }

  /** Snapshot of current delivery state. */
  public getState(): FallbackState {
    return {
      consecutiveFailures: this.consecutiveFailures,
      activePath: this.activePath,
      pendingChunkCount: this.pendingCount,
      highestAckedSequence: this.highestAckedSequence,
    };
  }

  private get fallbackThreshold(): number {
    return this.config.fallbackFailureThreshold ?? DEFAULT_FALLBACK_THRESHOLD;
  }

  private get recoveryIntervalMs(): number {
    return this.config.primaryRecoveryIntervalMs ?? DEFAULT_RECOVERY_INTERVAL_MS;
  }

  private handleAck(watermark: number, channel = 0): void {
    if (this.aborted) return;
    this.consecutiveFailures = 0;
    void this.applyAck(watermark, channel);
  }

  private async applyAck(watermark: number, channel = 0): Promise<void> {
    if (channel === 0) {
      this.highestAckedSequence = Math.max(this.highestAckedSequence, watermark - 1);
    }
    // Notify before pruning so stop() cannot observe an empty queue before sync callbacks run.
    this.config.onAck?.(watermark, channel);
    const store = this.config.opfsStore;
    await store.pruneChunks(watermark, channel);
    await this.refreshPendingCount();
    this.requestFlush();
  }

  private async refreshPendingCount(): Promise<void> {
    const state = await this.config.opfsStore.getState();
    this.pendingCount = state.pendingChunks.length;
  }

  private handlePrimaryError(error: DeliveryError): void {
    if (this.stopped) return;
    if (error.code === "auth_expired") {
      void this.handleAuthExpiry(error);
      return;
    }
    this.consecutiveFailures += 1;
    this.config.onError?.(error);
    const shouldSwitch =
      this.config.shouldFallback !== undefined
        ? this.config.shouldFallback(this.getState())
        : this.consecutiveFailures >= this.fallbackThreshold;
    if (shouldSwitch) this.switchToFallback();
  }

  private handleFallbackError(error: DeliveryError): void {
    if (this.stopped) return;
    if (error.code === "auth_expired") {
      void this.handleAuthExpiry(error);
      return;
    }
    this.consecutiveFailures += 1;
    this.config.onError?.(error);
    // Fallback is the last tier: no further degradation, just retry with backoff.
  }

  private async handleAuthExpiry(error: DeliveryError): Promise<void> {
    const refresh = this.config.refreshAccessToken;
    if (refresh === undefined) {
      this.config.onError?.(error);
      return;
    }
    try {
      const token = await refresh();
      this.currentToken = token;
      if (this.primary !== null) this.primary.setAccessToken(token);
      if (this.fallback !== null) this.fallback.setAccessToken(token);
      if (this.activePath === "primary" && this.primary !== null) {
        void this.primary.connect();
      }
    } catch {
      this.config.onError?.(error);
    }
  }

  private switchToFallback(): void {
    if (this.activePath === "fallback") return;
    this.activePath = "fallback";
    if (this.primary !== null) this.primary.disconnect();
    void this.persistPath("fallback");
    this.config.onPathChanged?.("fallback");
    this.scheduleRecoveryCheck();
    this.requestFlush();
  }

  private switchToPrimary(): void {
    if (this.activePath === "primary") return;
    this.activePath = "primary";
    this.clearRecoveryTimer();
    void this.persistPath("primary");
    this.config.onPathChanged?.("primary");
    this.requestFlush();
  }

  private async persistPath(path: DeliveryPath): Promise<void> {
    try {
      await this.config.opfsStore.updateState({ deliveryPath: path });
    } catch {
      // Store failures surface through subsequent flush errors; ignore here.
    }
  }

  private scheduleRecoveryCheck(): void {
    if (this.recoveryTimer !== null) return;
    this.recoveryTimer = setTimeout(() => {
      this.recoveryTimer = null;
      void this.periodicPrimaryCheck();
    }, this.recoveryIntervalMs);
  }

  private async periodicPrimaryCheck(): Promise<void> {
    if (this.stopped || this.activePath !== "fallback" || this.primary === null) return;
    const healthy = await this.primary.probe();
    if (healthy && !this.stopped && this.activePath === "fallback") {
      this.switchToPrimary();
    } else if (!this.stopped && this.activePath === "fallback") {
      this.scheduleRecoveryCheck();
    }
  }

  private requestFlush(): void {
    if (this.aborted) return;
    if (this.flushInFlight) {
      this.flushRequested = true;
      return;
    }
    void this.flushLoop();
  }

  private async flushLoop(): Promise<void> {
    if (!this.started || this.aborted) return;
    if (this.flushInFlight) {
      this.flushRequested = true;
      return;
    }
    this.flushInFlight = true;
    try {
      const unacked = await this.config.opfsStore.getUnackedChunks();
      if (this.aborted) return;
      this.pendingCount = unacked.length;
      if (unacked.length > 0) {
        const primary = this.primary;
        const fallback = this.fallback;
        if (primary !== null && fallback !== null) {
          if (this.activePath === "primary") {
            for (const frame of unacked) {
              if (this.aborted) break;
              primary.sendChunk(frame);
            }
          } else {
            for (const frame of unacked) {
              if (this.aborted) break;
              void fallback.sendChunk(frame);
            }
          }
        }
      }
    } finally {
      this.flushInFlight = false;
    }
    if (this.aborted) return;
    if (this.flushRequested) {
      this.flushRequested = false;
      void this.flushLoop();
    } else if (this.pendingCount > 0 && !this.stopped) {
      this.scheduleFlushTimer();
    }
  }

  private async waitForDrain(): Promise<void> {
    const deadline = Date.now() + this.stopFlushDeadlineMs;
    for (;;) {
      if (this.aborted) return;
      const unacked = await this.config.opfsStore.getUnackedChunks();
      this.pendingCount = unacked.length;
      if (this.aborted || unacked.length === 0 || Date.now() >= deadline) return;
      await realDelay(STOP_POLL_INTERVAL_MS);
    }
  }

  private scheduleFlushTimer(): void {
    if (this.flushTimer !== null || this.stopped) return;
    this.flushTimer = setTimeout(() => {
      this.flushTimer = null;
      void this.flushLoop();
    }, FLUSH_POLL_INTERVAL_MS);
  }

  private clearFlushTimer(): void {
    if (this.flushTimer !== null) {
      clearTimeout(this.flushTimer);
      this.flushTimer = null;
    }
  }

  private clearRecoveryTimer(): void {
    if (this.recoveryTimer !== null) {
      clearTimeout(this.recoveryTimer);
      this.recoveryTimer = null;
    }
  }
}
