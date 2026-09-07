/**
 * MediaRecorder wrapper: timesliced capture with a start/stop promise API.
 */

import type { AudioCodec } from "./types";

/** Options for {@link AudioCapture}. */
export interface CaptureOptions {
  /** MediaRecorder timeslice in ms. Default 250. */
  timesliceMs?: number;
  /** Preferred mimeType; falls back to the browser default when unsupported. */
  mimeType?: string;
}

/** Default MediaRecorder mimeType for a codec. */
export function mimeTypeForCodec(codec: AudioCodec): string {
  switch (codec) {
    case "opus":
      return "audio/webm;codecs=opus";
    case "pcm":
      return "audio/webm;codecs=pcm";
  }
}

/**
 * Thin wrapper around `MediaRecorder`.
 *
 * Chunks are delivered to `onChunk` as they are produced. While `stop()` is
 * in flight, the final chunk(s) are collected and returned by the promise
 * instead (they are NOT also passed to `onChunk`), so the caller can tag the
 * last chunk (e.g. end-of-stream) without double-delivery.
 */
export class AudioCapture {
  private readonly recorder: MediaRecorder;
  private readonly timesliceMs: number;
  private readonly onChunk: (blob: Blob) => void;
  private stopping = false;

  /**
   * @param stream The captured media stream.
   * @param onChunk Receives every dataavailable blob while recording.
   * @param options Capture options.
   * @throws Error if MediaRecorder is unavailable in this environment.
   */
  public constructor(stream: MediaStream, onChunk: (blob: Blob) => void, options?: CaptureOptions) {
    if (typeof MediaRecorder === "undefined") {
      throw new Error("MediaRecorder is not supported in this environment");
    }
    this.onChunk = onChunk;
    this.timesliceMs = options?.timesliceMs ?? 250;
    const requested = options?.mimeType;
    const mimeType =
      requested !== undefined && MediaRecorder.isTypeSupported(requested) ? requested : undefined;
    this.recorder = mimeType === undefined ? new MediaRecorder(stream) : new MediaRecorder(stream, { mimeType });
    this.recorder.ondataavailable = (event) => {
      if (event.data.size === 0 || this.stopping) return;
      this.onChunk(event.data);
    };
  }

  /**
   * Start recording. Resolves once the recorder has actually started
   * (`onstart` fired); rejects if the recorder errors before starting.
   */
  public start(): Promise<void> {
    return new Promise((resolve, reject) => {
      this.recorder.onstart = () => resolve();
      this.recorder.onerror = () => reject(new Error("MediaRecorder failed to start"));
      this.recorder.start(this.timesliceMs);
    });
  }

  /** Pause capture (delivery of already-captured chunks is unaffected). */
  public pause(): void {
    this.recorder.pause();
  }

  /** Resume capture after a pause. */
  public resume(): void {
    this.recorder.resume();
  }

  /**
   * Stop recording. Resolves with the chunk(s) produced during the stop
   * sequence (the final flush), which are not forwarded to `onChunk`.
   */
  public stop(): Promise<Blob[]> {
    return new Promise((resolve) => {
      const blobs: Blob[] = [];
      this.stopping = true;
      this.recorder.ondataavailable = (event) => {
        if (event.data.size > 0) blobs.push(event.data);
      };
      this.recorder.onstop = () => {
        this.stopping = false;
        resolve(blobs);
      };
      if (this.recorder.state === "inactive") {
        this.stopping = false;
        resolve(blobs);
        return;
      }
      this.recorder.stop();
    });
  }

  /** The mimeType in use (browser default may yield an empty string). */
  public get mimeType(): string {
    return this.recorder.mimeType;
  }

  /** The underlying MediaRecorder state: "inactive" | "recording" | "paused". */
  public get state(): string {
    return this.recorder.state;
  }
}
