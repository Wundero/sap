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
  /** Capture channel index this recorder is bound to. Default 0. */
  channelIndex?: number;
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
  private readonly channel: number;
  private stopping = false;

  /**
   * @param stream The captured media stream.
   * @param onChunk Receives every dataavailable blob while recording.
   * @param options Capture options.
   * @throws Error if MediaRecorder is unavailable in this environment.
   */
  public constructor(
    stream: MediaStream,
    onChunk: (blob: Blob) => void,
    options?: CaptureOptions,
  ) {
    if (typeof MediaRecorder === "undefined") {
      throw new Error("MediaRecorder is not supported in this environment");
    }
    this.onChunk = onChunk;
    this.channel = options?.channelIndex ?? 0;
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

  /** The channel index this capture was configured with (default 0). */
  public get channelIndex(): number {
    return this.channel;
  }

  /** The underlying MediaRecorder state: "inactive" | "recording" | "paused". */
  public get state(): string {
    return this.recorder.state;
  }
}

/**
 * Split a (multi-channel) MediaStream into per-channel mono MediaStreams.
 *
 * Uses `AudioContext` + `ChannelSplitterNode` + one
 * `MediaStreamAudioDestinationNode` per channel, producing exactly
 * `channels` mono streams. Graceful mono degradation: when `AudioContext`
 * is unavailable, the stream has no audio tracks, the track reports fewer
 * usable channels than requested, or graph construction fails, the return
 * value is `[stream]` (the original stream, mono channel 0).
 *
 * @param stream Source media stream.
 * @param channels Number of channels to split into. `<= 1` returns `[stream]`.
 * @returns One mono MediaStream per channel index, or `[stream]` on degradation.
 */
export function splitChannels(stream: MediaStream, channels: number): MediaStream[] {
  if (channels <= 1) return [stream];
  if (typeof AudioContext === "undefined") return [stream];
  const tracks = stream.getAudioTracks();
  if (tracks.length === 0) return [stream];
  const settings = tracks[0].getSettings?.();
  if (settings !== undefined && typeof settings.channelCount === "number" && settings.channelCount < channels) {
    return [stream];
  }
  try {
    const context = new AudioContext();
    const source = context.createMediaStreamSource(stream);
    const splitter = context.createChannelSplitter(channels);
    source.connect(splitter);
    const streams: MediaStream[] = [];
    for (let index = 0; index < channels; index++) {
      const destination = context.createMediaStreamDestination();
      splitter.connect(destination, index, 0);
      streams.push(destination.stream);
    }
    return streams;
  } catch {
    return [stream];
  }
}

/**
 * Multi-channel capture: one {@link AudioCapture} per channel stream.
 *
 * Each channel's chunks are delivered to `onChunk` tagged with the channel
 * index. All channels share the capture options; each inner capture records
 * its own channel index. The single-stream {@link AudioCapture} API is
 * unchanged — use this class only when capturing more than one channel.
 */
export class MultiChannelAudioCapture {
  private readonly captures: AudioCapture[];

  /**
   * @param streams One media stream per channel (see {@link splitChannels}).
   * @param onChunk Receives each blob together with its channel index.
   * @param options Capture options applied to every channel (timeslice, mimeType).
   * @throws Error if MediaRecorder is unavailable in this environment.
   */
  public constructor(
    streams: MediaStream[],
    onChunk: (blob: Blob, channelIndex: number) => void,
    options?: CaptureOptions,
  ) {
    this.captures = streams.map((stream, channelIndex) => {
      return new AudioCapture(stream, (blob) => onChunk(blob, channelIndex), {
        ...options,
        channelIndex,
      });
    });
  }

  /** Start every channel. Resolves once all recorders have started. */
  public async start(): Promise<void> {
    for (const capture of this.captures) {
      await capture.start();
    }
  }

  /** Pause every channel. */
  public pause(): void {
    for (const capture of this.captures) capture.pause();
  }

  /** Resume every channel. */
  public resume(): void {
    for (const capture of this.captures) capture.resume();
  }

  /**
   * Stop every channel. Resolves with the final-flush blobs per channel,
   * indexed by channel (channels without a capture yield empty arrays).
   */
  public async stop(): Promise<Blob[][]> {
    return Promise.all(this.captures.map((capture) => capture.stop()));
  }

  /** The mimeType of the first channel (browser default may yield an empty string). */
  public get mimeType(): string {
    return this.captures[0]?.mimeType ?? "";
  }

  /** The number of active channel captures. */
  public get channelCount(): number {
    return this.captures.length;
  }

  /** "recording" while any channel records, "paused" while any paused, else "inactive". */
  public get state(): string {
    const states = this.captures.map((capture) => capture.state);
    if (states.includes("recording")) return "recording";
    if (states.includes("paused")) return "paused";
    return "inactive";
  }
}
