/**
 * Shared public types for the SAP client SDK.
 *
 * Single source of truth for every type shared between the SDK's internal
 * modules (framing, capture, OPFS store, delivery, service worker) and the
 * public API. Downstream modules MUST import from here rather than
 * re-declaring these types.
 */

import type { DeliveryManagerOptions } from "./delivery";
import type { OPFSStore } from "./opfs-store";
import type { FetchLike, SdkTransport } from "./transport";

/** Audio codec used for MediaRecorder capture. */
export type AudioCodec = "opus" | "pcm";

/** The delivery path currently carrying chunks to the server. */
export type DeliveryPath = "primary" | "fallback";

/** Machine-readable failure categories for {@link DeliveryError}. */
export type DeliveryErrorCode =
  | "connect_failed"
  | "send_failed"
  | "auth_expired"
  | "server_error";

/** Snapshot of recorder state exposed by the public API. */
export interface RecorderState {
  /** True while MediaRecorder is capturing. */
  capturing: boolean;
  /** Path chunks are currently sent through. */
  deliveryPath: DeliveryPath;
  /** Chunks durably stored but not yet acked by the server. */
  pendingChunkCount: number;
  /** Highest sequence index acked by the server (watermark - 1). */
  highestAckedSequence: number;
  /** Total chunks captured since start. */
  totalChunksCaptured: number;
  /** Total chunks acked since start. */
  totalChunksAcked: number;
  /** Consecutive delivery failures on the current path. */
  consecutiveFailures: number;
}

/** State snapshot passed to the `shouldFallback` predicate. */
export interface FallbackState {
  consecutiveFailures: number;
  activePath: DeliveryPath;
  pendingChunkCount: number;
  highestAckedSequence: number;
}

/**
 * Error raised by the delivery layer.
 *
 * `Object.setPrototypeOf` is called explicitly so `instanceof DeliveryError`
 * remains correct under the ES2022 transpilation target.
 */
export class DeliveryError extends Error {
  public constructor(
    message: string,
    /** The delivery path that failed. */
    public readonly path: DeliveryPath,
    /** Machine-readable failure category. */
    public readonly code: DeliveryErrorCode,
    /** Whether retrying the same operation may succeed. */
    public readonly retryable: boolean,
  ) {
    super(message);
    this.name = "DeliveryError";
    Object.setPrototypeOf(this, DeliveryError.prototype);
  }
}

/** Configuration for `ReliableAudioRecorder`. */
export interface ReliableAudioRecorderConfig {
  /** Session ID from live-gateway. */
  sessionId: string;
  /** Access token for authentication. */
  accessToken: string;
  /** Refresh token for auth renewal. */
  refreshToken: string;
  /** WebSocket base URL for the recording stream (e.g. "wss://sap.example.com"). */
  primaryUrl: string;
  /** HTTP base URL (or fallback origin) for same-origin chunk uploads. */
  fallbackUrl: string;
  /** Audio codec. Default "opus". */
  codec?: AudioCodec;
  /** Timeslice interval for MediaRecorder in ms. Default 250. */
  timesliceMs?: number;
  /**
   * Number of capture channels. Default 1 (mono, channel 0, V1 frames).
   * When > 1, capture is split into per-channel mono streams (see
   * `splitChannels`) and each frame carries its channel index (V2 framing);
   * sequence indices are per channel, starting at 0.
   */
  channels?: number;
  /** Consecutive primary failures before switching to fallback. Default 10. */
  fallbackFailureThreshold?: number;
  /** Custom predicate deciding when to fall back. Overrides the threshold. */
  shouldFallback?: (state: FallbackState) => boolean;
  /** Interval (ms) for periodic primary health checks while on fallback. Default 30000. */
  primaryRecoveryIntervalMs?: number;
  /** Options forwarded to the internal DeliveryManager (test seam / tuning). */
  deliveryManagerOptions?: DeliveryManagerOptions;
  /** Durable chunk store to use instead of auto-detecting (test seam). */
  opfsStore?: OPFSStore;
  /** Shared transport providing fetch/header/credential seams. */
  transport?: SdkTransport;
  /** Injectable fetch implementation for the fallback path. */
  fetch?: FetchLike;
  /** Additional fallback headers sourced from the shared transport seam. */
  getHeaders?: () => Record<string, string> | Promise<Record<string, string>>;
  /** Injectable WebSocket factory for the primary path. */
  openWebSocket?: (url: string) => WebSocket;
  /** Use an already-open stream instead of requesting a new microphone. */
  mediaStream?: MediaStream;
  /** Called for JSON events on the primary WebSocket (e.g. live transcripts). */
  onEvent?: (event: Record<string, unknown>) => void;
  /** Called when a chunk is queued to the OPFS store. */
  onChunkQueued?: (sequenceIndex: number, channelIndex?: number) => void;
  /** Called when a chunk is acknowledged by the server. */
  onChunkAcked?: (sequenceIndex: number, channelIndex?: number) => void;
  /** Called when the active delivery path changes. */
  onPathChanged?: (path: DeliveryPath) => void;
  /** Called when all chunks are synced and the session can be deleted. */
  onSyncComplete?: () => void;
  /** Called on non-retryable or repeated errors. */
  onError?: (error: DeliveryError) => void;
}
