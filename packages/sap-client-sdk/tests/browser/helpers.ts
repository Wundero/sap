/**
 * Typed view of the browser harness (`fixtures/harness.js`) and shared helpers.
 *
 * The harness loads the SDK bundle into `window.sdk` and exposes test seams on
 * `window.__harness`. These interfaces mirror the SDK's public surface *as seen
 * through the structured-clone boundary* — plain data, no class identity.
 */

import type { Page } from "@playwright/test";

/** A decoded frame as seen through the page-evaluate boundary. */
export interface DecodedFrameLike {
  sequenceIndex: number;
  payloadLength: number;
  flags: number;
  payload: ArrayBuffer;
}

/** Recorder state snapshot (plain data). */
export interface RecorderStateLike {
  capturing: boolean;
  deliveryPath: "primary" | "fallback";
  pendingChunkCount: number;
  highestAckedSequence: number;
  totalChunksCaptured: number;
  totalChunksAcked: number;
  consecutiveFailures: number;
}

/** The recorder instance exposed by the harness. */
export interface RecorderLike {
  start(): Promise<void>;
  stop(): Promise<void>;
  getState(): RecorderStateLike;
  pause(): void;
  resume(): void;
  destroy(): void;
}

/** Persisted store state (plain data). */
export interface StoreStateLike {
  highestAckedSequence: number;
  deliveryPath: "primary" | "fallback";
  pendingChunks: Array<{ seq: number; offset: number; length: number }>;
}

/** OPFS store instance exposed by the harness. */
export interface StoreLike {
  init(sessionId: string): Promise<void>;
  appendChunk(frame: ArrayBuffer): Promise<void>;
  getUnackedChunks(): Promise<ArrayBuffer[]>;
  pruneChunks(watermark: number): Promise<void>;
  getState(): Promise<StoreStateLike>;
  deleteSession(): Promise<void>;
  /** Present on the OPFS worker backend; used to release the SyncAccessHandle. */
  dispose?: () => void;
}

/** One frame recorded by the mock server (`GET /__chunks/{id}`). */
export interface ServerChunk {
  seq: number;
  flags: number;
  payloadLength: number;
  payloadBase64: string;
}

/** Mock server chunk-state response body. */
export interface ServerChunksResponse {
  watermark: number;
  chunks: ServerChunk[];
}

/** Recorder configuration as passed from the spec into the page. */
export interface RecorderConfigLike {
  sessionId: string;
  accessToken: string;
  refreshToken: string;
  primaryUrl: string;
  fallbackUrl: string;
  codec?: "opus" | "pcm";
  timesliceMs?: number;
  fallbackFailureThreshold?: number;
  primaryRecoveryIntervalMs?: number;
  onChunkQueued?: (sequenceIndex: number) => void;
  onChunkAcked?: (sequenceIndex: number) => void;
  onPathChanged?: (path: string) => void;
  onSyncComplete?: () => void;
  onError?: (error: unknown) => void;
  deliveryManagerOptions?: {
    sleep?: (ms: number) => Promise<void>;
    stopFlushDeadlineMs?: number;
  };
}

/** The SDK surface `fixtures/harness.js` puts on `window.sdk`. */
export interface SdkLike {
  ReliableAudioRecorder: new (config: RecorderConfigLike) => RecorderLike;
  createStorage(): StoreLike;
  encodeFrame(seq: number, payload: ArrayBuffer, flags: number): ArrayBuffer;
  decodeFrame(frame: ArrayBuffer): DecodedFrameLike;
  FRAME_AUDIO: number;
  FRAME_EOS: number;
  FRAME_HEADER_SIZE: number;
  AudioCapture: new (
    stream: MediaStream,
    onChunk: (blob: Blob) => void,
    options?: { timesliceMs?: number; mimeType?: string },
  ) => {
    start(): Promise<void>;
    stop(): Promise<Blob[]>;
    pause(): void;
    resume(): void;
    readonly mimeType: string;
    readonly state: string;
  };
}

/** The helper surface `fixtures/harness.js` puts on `window.__harness`. */
export interface HarnessLike {
  createFakeAudioStream(): Promise<MediaStream>;
  patchGetUserMedia(): void;
  resetServer(): Promise<void>;
  getServerChunks(sessionId: string): Promise<ServerChunksResponse>;
}

declare global {
  interface Window {
    sdk: SdkLike;
    __harness: HarnessLike;
  }
}

/** Navigate to the harness page and wait for the SDK bundle to load. */
export async function gotoHarness(page: Page): Promise<void> {
  await page.goto("/index.html");
  await page.waitForFunction(() => window.sdk !== undefined);
}

/** A fresh, collision-free session id for a test. */
export function newSessionId(): string {
  return `sess-${Math.random().toString(36).slice(2, 10)}`;
}
