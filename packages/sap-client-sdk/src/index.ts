/**
 * sap-client-sdk: `ReliableAudioRecorder` — browser audio capture with OPFS
 * durability and dual-path (WebSocket + HTTP fallback) delivery.
 *
 * Re-exports the public types and the service-worker registration helpers so
 * callers get a single entry point.
 */

import { AudioCapture, mimeTypeForCodec } from "./capture";
import { DeliveryManager } from "./delivery";
import { encodeFrame, FRAME_AUDIO, FRAME_EOS } from "./framing";
import { createStorage } from "./opfs-store";
import type { OPFSStore } from "./opfs-store";
import { registerServiceWorker, unregisterServiceWorker } from "./sw-register";
import type {
  DeliveryError,
  DeliveryPath,
  RecorderState,
  ReliableAudioRecorderConfig,
} from "./types";

export { AudioCapture, mimeTypeForCodec } from "./capture";
export type { CaptureOptions } from "./capture";
export { DeliveryManager } from "./delivery";
export type { DeliveryConfig, DeliveryManagerOptions } from "./delivery";
export { encodeFrame, decodeFrame, FRAME_AUDIO, FRAME_EOS, FRAME_HEADER_SIZE } from "./framing";
export type { DecodedFrame } from "./framing";
export { createStorage } from "./opfs-store";
export type { OPFSStore, StoreState, PendingChunk } from "./opfs-store";
export { registerServiceWorker, unregisterServiceWorker } from "./sw-register";
export { DeliveryError } from "./types";
export type {
  AudioCodec,
  DeliveryErrorCode,
  DeliveryPath,
  FallbackState,
  RecorderState,
  ReliableAudioRecorderConfig,
} from "./types";

/** Default service worker script path (served from the origin root). */
const DEFAULT_SW_SCRIPT_URL = "/sw.js";

/** Derive an HTTP base URL from a WebSocket URL (for the auth-refresh endpoint). */
function httpBaseForWs(url: string): string {
  return url.replace(/^ws/, "http");
}

/**
 * A resilient browser audio recorder.
 *
 * Capture is timesliced via `MediaRecorder`; each chunk is framed, appended to
 * an OPFS-backed durable store, and delivered through a WebSocket primary path
 * with automatic HTTP fallback. Chunks survive tab crashes and browser restarts
 * and are replayed by the service worker until the server acknowledges them.
 */
export class ReliableAudioRecorder {
  private readonly config: ReliableAudioRecorderConfig;
  private readonly store: OPFSStore;
  private capture: AudioCapture | null = null;
  private delivery: DeliveryManager | null = null;

  private nextSeq = 0;
  private eosSeq: number | null = null;
  private highestAcked = -1;
  private totalChunksCaptured = 0;
  private totalChunksAcked = 0;
  private capturing = false;
  private synced = false;

  public constructor(config: ReliableAudioRecorderConfig) {
    this.config = config;
    this.store = config.opfsStore ?? createStorage();
  }

  /** Start capture and delivery. Resolves once capture has begun. */
  public async start(): Promise<void> {
    if (this.capturing) return;

    void registerServiceWorker(DEFAULT_SW_SCRIPT_URL).catch(() => {
      // Service worker registration is best-effort; delivery still works.
    });

    const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    const mimeType = mimeTypeForCodec(this.config.codec ?? "opus");
    this.capture = new AudioCapture(stream, (blob) => void this.onChunk(blob), {
      timesliceMs: this.config.timesliceMs ?? 250,
      mimeType,
    });

    this.delivery = new DeliveryManager(
      {
        sessionId: this.config.sessionId,
        accessToken: this.config.accessToken,
        primaryUrl: this.config.primaryUrl,
        fallbackUrl: this.config.fallbackUrl,
        fallbackFailureThreshold: this.config.fallbackFailureThreshold,
        shouldFallback: this.config.shouldFallback,
        primaryRecoveryIntervalMs: this.config.primaryRecoveryIntervalMs,
        refreshAccessToken: () => this.refreshAccessToken(),
        opfsStore: this.store,
        onAck: (watermark) => this.onAck(watermark),
        onPathChanged: (path) => this.config.onPathChanged?.(path),
        onError: (error) => this.config.onError?.(error),
      },
      this.config.deliveryManagerOptions,
    );

    await this.delivery.start();
    await this.capture.start();
    this.capturing = true;
  }

  /**
   * Stop capture. Resolves once the remaining chunks (including the end-of-stream
   * marker) are durably queued — not necessarily fully synced; `onSyncComplete`
   * fires separately when the server has acknowledged everything.
   */
  public async stop(): Promise<void> {
    if (!this.capturing) return;
    const finalBlobs = await this.capture?.stop();
    this.capturing = false;

    if (finalBlobs !== undefined) {
      for (const blob of finalBlobs) {
        await this.appendFrame(await blob.arrayBuffer(), FRAME_AUDIO);
      }
    }
    this.eosSeq = await this.appendFrame(new ArrayBuffer(0), FRAME_EOS);

    await this.delivery?.stop();
    if (this.synced) await this.store.deleteSession();
  }

  /** Snapshot of current recorder state. */
  public getState(): RecorderState {
    const deliveryState = this.delivery?.getState() ?? {
      consecutiveFailures: 0,
      activePath: "primary" as DeliveryPath,
      pendingChunkCount: 0,
      highestAckedSequence: this.highestAcked,
    };
    return {
      capturing: this.capturing,
      deliveryPath: deliveryState.activePath,
      pendingChunkCount: deliveryState.pendingChunkCount,
      highestAckedSequence: deliveryState.highestAckedSequence,
      totalChunksCaptured: this.totalChunksCaptured,
      totalChunksAcked: this.totalChunksAcked,
      consecutiveFailures: deliveryState.consecutiveFailures,
    };
  }

  /** Pause capture without pausing delivery of already-captured chunks. */
  public pause(): void {
    this.capture?.pause();
  }

  /** Resume capture after a pause. */
  public resume(): void {
    this.capture?.resume();
  }

  /**
   * Destroy the recorder: stop capture and abort in-flight delivery. OPFS data
   * is preserved so the session can be recovered on a later `start()`.
   */
  public destroy(): void {
    this.capturing = false;
    if (this.capture !== null) {
      void this.capture.stop();
      this.capture = null;
    }
    if (this.delivery !== null) {
      void this.delivery.stop();
      this.delivery = null;
    }
  }

  private async onChunk(blob: Blob): Promise<void> {
    await this.appendFrame(await blob.arrayBuffer(), FRAME_AUDIO);
  }

  private async appendFrame(payload: ArrayBuffer, flags: number): Promise<number> {
    const seq = this.nextSeq;
    this.nextSeq += 1;
    await this.store.appendChunk(encodeFrame(seq, payload, flags));
    this.totalChunksCaptured += 1;
    this.config.onChunkQueued?.(seq);
    this.delivery?.notifyChunkQueued();
    return seq;
  }

  private onAck(watermark: number): void {
    const highest = watermark - 1;
    for (let seq = this.highestAcked + 1; seq <= highest; seq++) {
      this.config.onChunkAcked?.(seq);
    }
    if (highest > this.highestAcked) this.highestAcked = highest;
    this.totalChunksAcked = watermark;
    if (this.eosSeq !== null && this.highestAcked >= this.eosSeq) this.syncComplete();
  }

  private syncComplete(): void {
    if (this.synced) return;
    this.synced = true;
    this.config.onSyncComplete?.();
    void unregisterServiceWorker().catch(() => {
      // Best-effort teardown; ignore registration errors.
    });
  }

  private async refreshAccessToken(): Promise<string> {
    const response = await fetch(`${httpBaseForWs(this.config.primaryUrl)}/v1/auth/refresh`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ refresh_token: this.config.refreshToken }),
    });
    if (!response.ok) {
      throw new Error(`token refresh failed with HTTP ${response.status}`);
    }
    const body: unknown = await response.json();
    if (typeof body !== "object" || body === null) {
      throw new Error("token refresh returned an invalid body");
    }
    const token = (body as Record<string, unknown>).access_token;
    if (typeof token !== "string" || token.length === 0) {
      throw new Error("token refresh returned no access_token");
    }
    return token;
  }
}
