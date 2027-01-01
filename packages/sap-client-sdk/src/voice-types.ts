/** Neutral speech-to-text adapter and voice-session API types. */

export type VoiceMode = "push-to-talk" | "conversation" | "always-on";

/** Shared voice-session states. Later modes add conversation/always-on transitions. */
export type VoiceState =
  | "idle"
  | "listening"
  | "user-speaking"
  | "thinking"
  | "agent-speaking"
  | "muted"
  | "error";

/** How push-to-talk is activated: held down, or toggled on/off. */
export type PushToTalkActivation = "hold" | "toggle";

export interface VoicePcmFrame {
  /** Mono 16 kHz floating-point samples in [-1, 1]. */
  samples: Float32Array;
  sampleRate: 16_000;
  startMs: number;
  endMs: number;
  streamId: number;
  channelIndex: number;
}

export interface VoiceTranscriptWord {
  text: string;
  startMs: number;
  endMs: number;
  /** True when this word joins the previous word without a space. */
  join?: boolean;
}

export interface VoiceTranscriptUpdate {
  text: string;
  final?: boolean;
  words?: VoiceTranscriptWord[];
  language?: string;
  endOfTurn?: boolean;
  endOfTurnProbability?: number;
}

export interface VoiceTranscriptionResult {
  text: string;
  words?: VoiceTranscriptWord[];
  language?: string;
  endOfTurn?: boolean;
  endOfTurnProbability?: number;
}

export type VoiceTranscriberAudio =
  | Float32Array
  | {
      samples: Float32Array;
      sampleRate?: number;
    };

export interface VoiceTranscribeOptions {
  signal?: AbortSignal;
  /** Optional live partial updates (used by full-pass adapters that emit them). */
  onUpdate?: (update: VoiceTranscriptUpdate) => void;
}

/**
 * Injected transcriber adapter. The voice core knows nothing about local models
 * or sap-server clients; adapters provide full-pass and optional streaming STT.
 */
export interface VoiceTranscriber {
  readonly supportsStreaming?: boolean;
  transcribe(
    audio: VoiceTranscriberAudio,
    options?: VoiceTranscribeOptions,
  ): Promise<VoiceTranscriptionResult>;
  transcribeStream?(
    frames: AsyncIterable<VoicePcmFrame>,
    options?: VoiceTranscribeOptions,
  ): AsyncIterable<VoiceTranscriptUpdate>;
  close?(): Promise<void> | void;
}

export type VoiceErrorCode =
  | "permission-denied"
  | "no-microphone"
  | "microphone-unavailable"
  | "microphone-unsupported"
  | "device-unplugged"
  | "page-suspended"
  | "transcription-failed"
  | "closed";

export class VoiceSessionError extends Error {
  public constructor(
    public readonly code: VoiceErrorCode,
    message: string,
    public readonly recoverable = true,
  ) {
    super(message);
    this.name = "VoiceSessionError";
    Object.setPrototypeOf(this, VoiceSessionError.prototype);
  }
}

export interface VoiceSessionState {
  state: VoiceState;
  mode: VoiceMode;
  muted: boolean;
  transcript: string;
  error: VoiceSessionError | null;
}

export interface VoiceStateChangeEvent {
  state: VoiceState;
  previous: VoiceState;
  mode: VoiceMode;
}

export interface VoiceTranscriptEvent {
  text: string;
  final: boolean;
  update?: VoiceTranscriptUpdate;
}

export interface VoiceTurnEvent {
  text: string;
  final: true;
  result: VoiceTranscriptionResult;
}

export interface VoiceSessionEventMap {
  /** Emitted on every state transition. */
  "state-change": VoiceStateChangeEvent;
  /** Live and final transcript text as soon as it is available. */
  transcript: VoiceTranscriptEvent;
  /** Completed push-to-talk turn from the full-pass transcription. */
  turn: VoiceTurnEvent;
  error: VoiceSessionError;
}

export interface VoiceScheduler {
  now(): number;
  setTimeout(callback: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

export interface VoicePcmCapture {
  start(): Promise<void>;
  stop(): Promise<void>;
  pause?(): Promise<void> | void;
  resume?(): Promise<void> | void;
}

export interface VoiceMediaDevices {
  getUserMedia(constraints: MediaStreamConstraints): Promise<MediaStream>;
  addEventListener?(type: string, listener: () => void): void;
  removeEventListener?(type: string, listener: () => void): void;
}

export interface VoiceVisibility {
  readonly hidden: boolean;
  subscribe(listener: (hidden: boolean) => void): () => void;
}

export interface VoiceSessionOptions {
  /** Voice mode. Only push-to-talk interactions are implemented in this unit. */
  mode?: VoiceMode;
  transcriber: VoiceTranscriber;
  /** Push-to-talk activation style. Default "hold". */
  activation?: PushToTalkActivation;
  /** Local audio kept before a press so the first word is not lost. Default 300 ms. */
  preRollMs?: number;
  /** Audio kept after release so the last word is not lost. Default 250 ms. */
  releaseTailMs?: number;
  /** Presses shorter than this are ignored as accidental taps. Default 150 ms. */
  minPressMs?: number;
  /** PCM capture frame duration when using the default browser capture. Default 100 ms. */
  frameMs?: number;
  /** Test seam: override microphone acquisition. */
  mediaDevices?: VoiceMediaDevices | (() => VoiceMediaDevices | undefined);
  /** Test seam: override PCM capture. */
  createCapture?: (
    stream: MediaStream,
    onFrame: (frame: VoicePcmFrame) => void,
  ) => VoicePcmCapture;
  /** Test seam: override page visibility events. */
  visibility?: VoiceVisibility;
  /** Test seam: override timers/clocks. */
  scheduler?: VoiceScheduler;
}
