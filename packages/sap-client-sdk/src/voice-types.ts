/** Neutral speech-to-text adapter and voice-session API types. */

import type {
  SpeechCleanupConfig,
  SpeechPlayer,
  SpeechSynthesizer,
} from "./speech";

export type VoiceMode = "push-to-talk" | "conversation" | "always-on";

/** Shared voice-session states. Always-on/wake phrase remains a later unit. */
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
  /** True when streaming updates can include end-of-turn probability scores. */
  readonly supportsEndOfTurn?: boolean;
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
  | "speech-failed"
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
  /** Text of the latest reply that was actually heard (completed sentences). */
  heardText: string;
  /** Text of the latest reply handed to playback so far. */
  spokenText: string;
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
  /** Aborted when the reply for this turn is interrupted or cancelled. */
  signal: AbortSignal;
}

export type VoiceInterruptedReason =
  | "barge-in"
  | "cancelled"
  | "mode-change"
  | "muted"
  | "closed";

export interface VoiceInterruptedEvent {
  /** Text handed to speech playback before the interruption. */
  spokenText: string;
  /** Completed sentences actually heard before the interruption. */
  heardText: string;
  reason: VoiceInterruptedReason;
}

export interface VoiceBackchannelEvent {
  text: string;
  /** True when the backchannel happened over an active agent reply. */
  overAgent: boolean;
}

export interface VoiceSpeechResult {
  spokenText: string;
  heardText: string;
  interrupted: boolean;
}

export type VoiceSpeakOptions = {
  /** Speech stream options, plus an optional external cancellation signal. */
  voice?: string;
  language?: string;
  cleanup?: SpeechCleanupConfig;
  signal?: AbortSignal;
};

export interface VoiceSessionEventMap {
  /** Emitted on every state transition. */
  "state-change": VoiceStateChangeEvent;
  /** Live and final transcript text as soon as it is available. */
  transcript: VoiceTranscriptEvent;
  /** Completed user turn from the full-pass transcription. */
  turn: VoiceTurnEvent;
  /** Emitted when a reply is stopped before it finishes (for example barge-in). */
  interrupted: VoiceInterruptedEvent;
  /** Emitted for short replies such as "mm-hm" that are not sent as turns. */
  backchannel: VoiceBackchannelEvent;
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
  /** Voice mode. Push-to-talk and conversation are implemented; always-on is reserved. */
  mode?: VoiceMode;
  transcriber: VoiceTranscriber;
  /** Push-to-talk activation style. Default "hold". */
  activation?: PushToTalkActivation;
  /** Speech synthesizer used by `voice.speak()` in conversation mode. */
  speaker?: SpeechSynthesizer;
  /** Optional shared SpeechPlayer; one is created lazily when speaking. */
  player?: SpeechPlayer;
  /** Local audio kept before a press so the first word is not lost. Default 300 ms. */
  preRollMs?: number;
  /** Audio kept after release so the last word is not lost. Default 250 ms. */
  releaseTailMs?: number;
  /** Presses shorter than this are ignored as accidental taps. Default 150 ms. */
  minPressMs?: number;
  /** PCM capture frame duration when using the default browser capture. Default 100 ms. */
  frameMs?: number;
  /** RMS level treated as speech in conversation mode. Default 0.02. */
  speechThreshold?: number;
  /** Sustained speech needed before a conversation turn starts. Default 120 ms. */
  speechStartMs?: number;
  /** Sustained speech needed to confirm a barge-in over agent playback. Default 250 ms. */
  bargeInConfirmMs?: number;
  /** Trailing silence that can end a conversation turn. Default 700 ms. */
  silenceMs?: number;
  /** End-of-turn probability that ends a turn after silence. Default 0.5. */
  endOfTurnThreshold?: number;
  /** Extra wait after silence for an end-of-turn score before falling back. Default 800 ms. */
  endOfTurnWaitMs?: number;
  /** Hard longest wait for a conversation turn. Default 30 s. */
  maxTurnMs?: number;
  /** Short reply phrases ignored as turns/backchannels; false disables the case. */
  backchannels?: readonly string[] | false;
  /** Maximum speech duration for a short reply/backchannel. Default 1200 ms. */
  backchannelMaxMs?: number;
  /** Ignore transcribed input matching recent agent speech. Default true. */
  echoSuppression?: boolean;
  /** How long recently spoken agent text remains eligible for echo matching. Default 5000 ms. */
  echoSuppressionWindowMs?: number;
  /** Similarity in [0,1] required to treat input as agent echo. Default 0.8. */
  echoSimilarityThreshold?: number;
  /** Minimum input words before echo similarity is applied. Default 2. */
  echoMinWords?: number;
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
