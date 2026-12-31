/** Neutral voice-session state machine: push-to-talk, conversation, speech, and barge-in. */

import {
  SpeechPlayer,
  type SpeechPlayerSnapshot,
  type SpeechSynthesizer,
} from "./speech";
import type {
  PushToTalkActivation,
  VoiceErrorCode,
  VoiceInterruptedReason,
  VoiceMetrics,
  VoiceMode,
  VoicePcmFrame,
  VoiceScheduler,
  VoiceSessionError,
  VoiceSessionEventMap,
  VoiceSessionState,
  VoiceSpeakOptions,
  VoiceSpeechResult,
  VoiceState,
  VoiceTranscriber,
  VoiceTranscriptionResult,
  VoiceTranscriptUpdate,
  VoiceWakeEventReason,
  VoiceWakeOutcome,
  VoiceWakeStatus,
} from "./voice-types";
import { VoiceSessionError as SessionError } from "./voice-types";

const SAMPLE_RATE = 16_000;
const DEFAULT_BACKCHANNELS = [
  "mm-hm",
  "mm hm",
  "mhm",
  "uh-huh",
  "uh huh",
  "mm",
  "hmm",
  "yeah",
  "ok",
  "okay",
  "right",
  "sure",
  "got it",
  "i see",
] as const;

export interface VoiceConversationConfig {
  speechThreshold: number;
  speechStartMs: number;
  bargeInConfirmMs: number;
  silenceMs: number;
  endOfTurnThreshold: number;
  endOfTurnWaitMs: number;
  maxTurnMs: number;
  backchannels: readonly string[] | false;
  backchannelMaxMs: number;
  echoSuppression: boolean;
  echoSuppressionWindowMs: number;
  echoSimilarityThreshold: number;
  echoMinWords: number;
}

export const DEFAULT_VOICE_CONVERSATION_CONFIG: VoiceConversationConfig = {
  speechThreshold: 0.02,
  speechStartMs: 120,
  bargeInConfirmMs: 250,
  silenceMs: 700,
  endOfTurnThreshold: 0.5,
  endOfTurnWaitMs: 800,
  maxTurnMs: 30_000,
  backchannels: DEFAULT_BACKCHANNELS,
  backchannelMaxMs: 1_200,
  echoSuppression: true,
  echoSuppressionWindowMs: 5_000,
  echoSimilarityThreshold: 0.8,
  echoMinWords: 2,
};

export const DEFAULT_WAKE_QUIET_MS = 15_000;

class AsyncFrameQueue implements AsyncIterable<VoicePcmFrame> {
  private readonly items: VoicePcmFrame[] = [];
  private readonly waiters: Array<(result: IteratorResult<VoicePcmFrame>) => void> = [];
  private closed = false;

  public push(frame: VoicePcmFrame): void {
    if (this.closed) return;
    const waiter = this.waiters.shift();
    if (waiter !== undefined) {
      waiter({ value: frame, done: false });
      return;
    }
    this.items.push(frame);
  }

  public close(): void {
    if (this.closed) return;
    this.closed = true;
    while (this.waiters.length > 0) {
      this.waiters.shift()?.({ value: undefined, done: true });
    }
  }

  public [Symbol.asyncIterator](): AsyncIterator<VoicePcmFrame> {
    return this;
  }

  public next(): Promise<IteratorResult<VoicePcmFrame>> {
    const item = this.items.shift();
    if (item !== undefined) return Promise.resolve({ value: item, done: false });
    if (this.closed) return Promise.resolve({ value: undefined, done: true });
    return new Promise((resolve) => {
      this.waiters.push(resolve);
    });
  }
}

type TurnPhase = "pressing" | "recording" | "releasing" | "finishing";

interface Turn {
  phase: TurnPhase;
  abort: AbortController;
  turnAbort: AbortController;
  liveAbort: AbortController;
  chunks: Float32Array[];
  sampleCount: number;
  minPressTimer: unknown;
  releaseTimer: unknown;
  liveQueue: AsyncFrameQueue | null;
  liveTask: Promise<void> | null;
}

interface ConversationTurn {
  phase: "recording" | "finishing";
  contentStarted: boolean;
  /** True for a pre-wake always-on utterance evaluated by the local detector. */
  wakeCheck: boolean;
  bargeIn: boolean;
  bargeInConfirmed: boolean;
  bargeInStartedAt: number;
  abort: AbortController;
  turnAbort: AbortController;
  liveAbort: AbortController;
  chunks: Float32Array[];
  sampleCount: number;
  liveQueue: AsyncFrameQueue | null;
  liveTask: Promise<void> | null;
  elapsedMs: number;
  voicedMs: number;
  speechMs: number;
  silenceMs: number;
  silenceReached: boolean;
  extraWaitMs: number;
  eouProbability: number | undefined;
  eouSupported: boolean;
  endOfTurnTimer: unknown;
  maxTurnTimer: unknown;
  lastLiveUpdate: VoiceTranscriptUpdate | null;
}

interface PendingBarge {
  chunks: Float32Array[];
  sampleCount: number;
  elapsedMs: number;
  voicedMs: number;
  silenceMs: number;
  startedAt: number;
}

interface ActiveSpeech {
  player: SpeechPlayer;
  speaker: SpeechSynthesizer;
  interrupted: boolean;
  reason: VoiceInterruptedReason | null;
  snapshot: SpeechPlayerSnapshot | null;
  replySignal: AbortController | null;
}

export interface VoiceWakeConfig {
  phrase: string | null;
  detector: VoiceTranscriber | null;
  quietMs: number;
}

export interface VoiceCoreDeps {
  transcriber: VoiceTranscriber;
  mode: VoiceMode;
  activation: PushToTalkActivation;
  preRollMs: number;
  releaseTailMs: number;
  minPressMs: number;
  scheduler: VoiceScheduler;
  conversation: VoiceConversationConfig;
  wake: VoiceWakeConfig;
  speaker?: SpeechSynthesizer;
  player?: SpeechPlayer;
  emit<K extends keyof VoiceSessionEventMap>(event: K, payload: VoiceSessionEventMap[K]): void;
}

/** Internal neutral state machine; browser microphone/session code wraps it. */
export class VoiceCore {
  private state: VoiceState = "idle";
  private mode: VoiceMode;
  private error: VoiceSessionError | null = null;
  private transcript = "";
  private preRoll: Float32Array[] = [];
  private preRollSamples = 0;
  private activeTurn: Turn | null = null;
  private speechOnsetMs = 0;
  private conversationTurn: ConversationTurn | null = null;
  private pendingBarge: PendingBarge | null = null;
  private player: SpeechPlayer | null;
  private readonly ownsPlayer: boolean;
  private activeSpeech: ActiveSpeech | null = null;
  private lastHeardText = "";
  private lastSpokenText = "";
  private recentSpeech: Array<{ text: string; at: number }> = [];
  private lastTurnAbort: AbortController | null = null;
  private closed = false;
  private lastTranscriptText: string | null = null;
  private lastTranscriptFinal = false;
  private readonly wakePhrase: string | null;
  private readonly wakeDetector: VoiceTranscriber | null;
  private readonly wakeQuietMs: number;
  private wakeAwake = false;
  private wakeQuietTimer: unknown = null;
  private readonly activeTimers = new Set<unknown>();
  private readonly counters = {
    wakeAttempts: 0,
    wakeDetections: 0,
    wakeFalseAccepts: 0,
    wakeMisses: 0,
    turnCount: 0,
    bargeInCount: 0,
    transcriptEvents: 0,
    transcriberCalls: 0,
    wakeDetectorCalls: 0,
    lastWakeDetectionLatencyMs: null as number | null,
    lastTurnLatencyMs: null as number | null,
    lastBargeInPauseLatencyMs: null as number | null,
    lastBargeInConfirmLatencyMs: null as number | null,
    activeTranscriptions: 0,
  };

  public constructor(private readonly deps: VoiceCoreDeps) {
    this.mode = deps.mode;
    this.player = deps.player ?? null;
    this.ownsPlayer = deps.player === undefined;
    this.wakePhrase = normalizeWakePhrase(deps.wake.phrase);
    this.wakeDetector = deps.wake.detector;
    this.wakeQuietMs = deps.wake.quietMs;
    this.assertWakeConfiguration();
  }

  public getState(): VoiceSessionState {
    const snapshot = this.activeSpeech?.player.getState() ?? null;
    const activeSpoken = this.activeSpeech?.speaker.spokenText;
    const spokenText =
      activeSpoken !== undefined && activeSpoken.length >= (snapshot?.spokenText.length ?? 0)
        ? activeSpoken
        : (snapshot?.spokenText ?? this.lastSpokenText);
    return {
      state: this.state,
      mode: this.mode,
      muted: this.state === "muted",
      listening:
        this.state === "listening" ||
        this.state === "user-speaking" ||
        this.state === "thinking" ||
        this.state === "agent-speaking",
      wake: this.wakeStatus(),
      transcript: this.transcript,
      error: this.error,
      heardText: snapshot?.heardText ?? this.lastHeardText,
      spokenText,
    };
  }

  public getMetrics(): VoiceMetrics {
    const snapshot = this.activeSpeech?.player.getState() ?? null;
    const activeSpoken = this.activeSpeech?.speaker.spokenText;
    const spokenText =
      activeSpoken !== undefined && activeSpoken.length >= (snapshot?.spokenText.length ?? 0)
        ? activeSpoken
        : (snapshot?.spokenText ?? this.lastSpokenText);
    return {
      ...this.counters,
      pendingTimers: this.activeTimers.size,
      bufferedAudioSamples: this.bufferedAudioSamples(),
      recentSpeechEntries: this.recentSpeech.length,
      listenerCount: 0,
      mediaDeviceListenerCount: 0,
      microphoneActive: false,
      activeTrackCount: 0,
      heardText: snapshot?.heardText ?? this.lastHeardText,
      spokenText,
    };
  }

  public recordWakeOutcome(outcome: VoiceWakeOutcome): void {
    if (outcome === "false-accept") this.counters.wakeFalseAccepts += 1;
    else this.counters.wakeMisses += 1;
  }

  private assertWakeConfiguration(): void {
    if (this.wakePhrase === null || this.mode !== "always-on") return;
    const detector = this.wakeDetector ?? this.deps.transcriber;
    if (detector.local !== true) {
      throw new SessionError(
        "wake-detector-required",
        "always-on wake phrase requires a local wakeDetector (or a transcriber marked local: true); refusing to send pre-wake audio or text to a server",
        false,
      );
    }
  }

  private wakeStatus(): VoiceWakeStatus {
    if (this.mode !== "always-on") {
      return { waiting: false, awake: false, phrase: null };
    }
    if (this.state === "muted" || this.state === "idle" || this.state === "error") {
      return { waiting: false, awake: false, phrase: this.wakePhrase };
    }
    if (this.wakePhrase === null) {
      return { waiting: false, awake: true, phrase: null };
    }
    return {
      waiting: !this.wakeAwake,
      awake: this.wakeAwake,
      phrase: this.wakePhrase,
    };
  }

  private emitWake(reason: VoiceWakeEventReason, text?: string): void {
    if (
      this.mode !== "always-on" &&
      reason !== "mode-change" &&
      reason !== "closed"
    ) {
      return;
    }
    this.deps.emit("wake", {
      ...this.wakeStatus(),
      reason,
      ...(text === undefined ? {} : { text }),
    });
  }

  private isWakeGated(): boolean {
    return this.mode === "always-on" && this.wakePhrase !== null;
  }

  private isWaitingForWake(): boolean {
    return this.isWakeGated() && !this.wakeAwake;
  }

  private armWakeQuietTimer(): void {
    if (!this.isWakeGated() || !this.wakeAwake || this.closed) return;
    this.clearWakeQuietTimer();
    if (!(this.wakeQuietMs > 0)) return;
    this.wakeQuietTimer = this.schedule(() => {
      this.wakeQuietTimer = null;
      this.handleWakeQuietTimeout();
    }, this.wakeQuietMs);
  }

  private clearWakeQuietTimer(): void {
    if (this.wakeQuietTimer !== null) {
      this.clearTimer(this.wakeQuietTimer);
      this.wakeQuietTimer = null;
    }
  }

  private handleWakeQuietTimeout(): void {
    if (this.closed || !this.isWakeGated() || !this.wakeAwake) return;
    this.stopActiveSpeech("wake-timeout", true);
    this.lastTurnAbort?.abort();
    this.lastTurnAbort = null;
    this.cancelConversationState();
    this.preRoll = [];
    this.preRollSamples = 0;
    this.speechOnsetMs = 0;
    this.wakeAwake = false;
    if (
      this.state === "user-speaking" ||
      this.state === "thinking" ||
      this.state === "agent-speaking"
    ) {
      this.transition("listening");
    }
    this.emitWake("quiet-timeout");
  }

  private bufferedAudioSamples(): number {
    return (
      this.preRollSamples +
      (this.activeTurn?.sampleCount ?? 0) +
      (this.conversationTurn?.sampleCount ?? 0) +
      (this.pendingBarge?.sampleCount ?? 0)
    );
  }

  private schedule(callback: () => void, ms: number): unknown {
    let fired = false;
    let handle: unknown;
    const wrapped = (): void => {
      fired = true;
      this.activeTimers.delete(handle);
      callback();
    };
    handle = this.deps.scheduler.setTimeout(wrapped, ms);
    if (!fired) this.activeTimers.add(handle);
    return handle;
  }

  private clearTimer(handle: unknown | null): void {
    if (handle === null || handle === undefined) return;
    this.activeTimers.delete(handle);
    this.deps.scheduler.clearTimeout(handle);
  }

  public get currentState(): VoiceState {
    return this.state;
  }

  public setMode(mode: VoiceMode): void {
    if (this.closed || mode === this.mode) return;
    if (mode === "always-on" && this.wakePhrase !== null) {
      const detector = this.wakeDetector ?? this.deps.transcriber;
      if (detector.local !== true) {
        throw new SessionError(
          "wake-detector-required",
          "always-on wake phrase requires a local wakeDetector (or a transcriber marked local: true); refusing to send pre-wake audio or text to a server",
          false,
        );
      }
    }
    const wasAlwaysOn = this.mode === "always-on";
    const hadActivity =
      this.activeTurn !== null ||
      this.conversationTurn !== null ||
      this.pendingBarge !== null ||
      this.activeSpeech !== null;
    this.stopActiveSpeech("mode-change", true);
    this.lastTurnAbort?.abort();
    this.lastTurnAbort = null;
    if (this.activeTurn !== null) this.cancelActiveTurn();
    this.cancelConversationState();
    this.clearWakeQuietTimer();
    this.wakeAwake = false;
    if (
      hadActivity &&
      (this.state === "user-speaking" ||
        this.state === "thinking" ||
        this.state === "agent-speaking")
    ) {
      this.transition("listening");
    }
    this.mode = mode;
    this.preRoll = [];
    this.preRollSamples = 0;
    this.speechOnsetMs = 0;
    this.deps.emit("state-change", {
      state: this.state,
      previous: this.state,
      mode: this.mode,
    });
    if (wasAlwaysOn || this.mode === "always-on") {
      this.emitWake("mode-change");
    }
  }

  public beginListening(): void {
    if (this.closed) return;
    this.stopActiveSpeech("cancelled", true);
    this.lastTurnAbort?.abort();
    this.lastTurnAbort = null;
    this.cancelActiveTurn();
    this.cancelConversationState();
    this.clearWakeQuietTimer();
    this.wakeAwake = false;
    this.preRoll = [];
    this.preRollSamples = 0;
    this.speechOnsetMs = 0;
    this.transcript = "";
    this.lastTranscriptText = null;
    this.lastTranscriptFinal = false;
    this.transition("listening");
    if (this.mode === "always-on") this.emitWake("start");
  }

  public resumeListening(): void {
    if (this.closed) return;
    this.stopActiveSpeech("cancelled", true);
    this.lastTurnAbort?.abort();
    this.lastTurnAbort = null;
    this.cancelActiveTurn();
    this.cancelConversationState();
    this.clearWakeQuietTimer();
    this.wakeAwake = false;
    this.preRoll = [];
    this.preRollSamples = 0;
    this.speechOnsetMs = 0;
    this.transition("listening");
    if (this.mode === "always-on") this.emitWake("start");
  }

  public setMuted(): void {
    if (this.closed) return;
    this.stopActiveSpeech("muted", true);
    this.cancelActiveTurn();
    this.cancelConversationState();
    this.lastTurnAbort?.abort();
    this.clearWakeQuietTimer();
    this.wakeAwake = false;
    this.preRoll = [];
    this.preRollSamples = 0;
    this.speechOnsetMs = 0;
    this.transition("muted");
    this.emitWake("muted");
  }

  public setIdle(): void {
    if (this.closed) return;
    this.stopActiveSpeech("cancelled", true);
    this.cancelActiveTurn();
    this.cancelConversationState();
    this.lastTurnAbort?.abort();
    this.clearWakeQuietTimer();
    this.wakeAwake = false;
    this.preRoll = [];
    this.preRollSamples = 0;
    this.speechOnsetMs = 0;
    this.transition("idle");
    this.emitWake("stopped");
  }

  public setError(error: VoiceSessionError): void {
    if (this.closed) return;
    this.stopActiveSpeech("cancelled", true);
    this.cancelActiveTurn();
    this.cancelConversationState();
    this.lastTurnAbort?.abort();
    this.clearWakeQuietTimer();
    this.wakeAwake = false;
    this.preRoll = [];
    this.preRollSamples = 0;
    this.speechOnsetMs = 0;
    this.error = error;
    if (this.state !== "error") this.transition("error", error);
    this.emitWake("error");
    this.deps.emit("error", error);
  }

  public fail(code: VoiceErrorCode, message: string, recoverable = true): VoiceSessionError {
    const error = new SessionError(code, message, recoverable);
    this.setError(error);
    return error;
  }

  public pushFrame(frame: VoicePcmFrame): void {
    if (this.closed || frame.samples.length === 0) return;
    if (this.mode === "conversation") {
      this.pushConversationFrame(frame);
      return;
    }
    if (this.mode === "always-on") {
      this.pushAlwaysOnFrame(frame);
      return;
    }
    if (this.state === "listening" && this.activeTurn === null) {
      this.pushPreRoll(frame.samples);
      return;
    }
    const turn = this.activeTurn;
    if (turn === null || this.state !== "user-speaking") return;
    if (turn.phase === "finishing") return;
    const samples = frame.samples.slice();
    const startMs = Math.round((turn.sampleCount * 1000) / SAMPLE_RATE);
    turn.sampleCount += samples.length;
    turn.chunks.push(samples);
    if (turn.liveQueue !== null) {
      const endMs = Math.round((turn.sampleCount * 1000) / SAMPLE_RATE);
      turn.liveQueue.push({
        samples: samples.slice(),
        sampleRate: SAMPLE_RATE,
        endMs,
        startMs,
        streamId: 0,
        channelIndex: 0,
      });
    }
  }

  private pushAlwaysOnFrame(frame: VoicePcmFrame): void {
    if (!this.isWaitingForWake()) {
      this.pushConversationFrame(frame);
      return;
    }
    const turn = this.conversationTurn;
    if (turn !== null) {
      if (turn.phase === "recording") this.appendConversationFrame(frame);
      return;
    }
    if (this.state !== "listening") return;
    const durationMs = frameDurationMs(frame);
    const voiced = frameRms(frame.samples) >= this.deps.conversation.speechThreshold;
    this.pushPreRoll(frame.samples);
    if (!voiced) {
      this.speechOnsetMs = 0;
      return;
    }
    this.speechOnsetMs += durationMs;
    if (this.speechOnsetMs >= this.deps.conversation.speechStartMs) {
      const chunks = this.preRoll.slice();
      const sampleCount = this.preRollSamples;
      const onsetMs = this.speechOnsetMs;
      this.preRoll = [];
      this.preRollSamples = 0;
      this.speechOnsetMs = 0;
      this.startConversationTurn(chunks, sampleCount, onsetMs, onsetMs, false, true);
    }
  }

  public pressPushToTalk(): boolean {
    if (this.closed || this.mode !== "push-to-talk") return false;
    if (this.deps.activation === "toggle") return this.togglePushToTalk();
    return this.startTurn();
  }

  public releasePushToTalk(): void {
    if (this.closed || this.deps.activation !== "hold") return;
    this.endTurn();
  }

  public togglePushToTalk(): boolean {
    if (this.closed || this.mode !== "push-to-talk") return false;
    if (this.activeTurn !== null) {
      this.endTurn();
      return false;
    }
    return this.startTurn();
  }

  public cancel(): void {
    if (this.closed) return;
    const hadActivity =
      this.activeTurn !== null ||
      this.conversationTurn !== null ||
      this.pendingBarge !== null ||
      this.activeSpeech !== null;
    this.stopActiveSpeech("cancelled", true);
    this.lastTurnAbort?.abort();
    this.lastTurnAbort = null;
    this.cancelActiveTurn();
    this.cancelConversationState();
    this.preRoll = [];
    this.preRollSamples = 0;
    this.speechOnsetMs = 0;
    if (
      hadActivity &&
      (this.state === "user-speaking" ||
        this.state === "thinking" ||
        this.state === "agent-speaking")
    ) {
      this.transition("listening");
    }
  }

  public async close(): Promise<void> {
    if (this.closed) return;
    this.stopActiveSpeech("closed", true);
    this.cancelActiveTurn();
    this.cancelConversationState();
    this.lastTurnAbort?.abort();
    this.lastTurnAbort = null;
    this.clearWakeQuietTimer();
    for (const handle of Array.from(this.activeTimers)) {
      this.clearTimer(handle);
    }
    this.wakeAwake = false;
    this.preRoll = [];
    this.preRollSamples = 0;
    if (this.state !== "idle") {
      const previous = this.state;
      this.state = "idle";
      this.error = null;
      this.deps.emit("state-change", { state: "idle", previous, mode: this.mode });
    }
    this.emitWake("closed");
    this.closed = true;
    const player = this.player;
    this.player = null;
    if (player !== null) {
      try {
        player.stop();
      } catch {
        // Best-effort playback stop.
      }
      if (this.ownsPlayer) {
        try {
          await player.close();
        } catch {
          // Best-effort player teardown.
        }
      }
    }
    try {
      await this.deps.speaker?.close?.();
    } catch {
      // Best-effort speaker teardown.
    }
    const detector = this.wakeDetector;
    if (detector !== null && detector !== this.deps.transcriber) {
      try {
        await detector.close?.();
      } catch {
        // Best-effort wake detector teardown.
      }
    }
  }

  /** Speak an agent reply, returning the text heard and spoken. */
  public async speak(
    text: string | AsyncIterable<string>,
    options: VoiceSpeakOptions = {},
  ): Promise<VoiceSpeechResult> {
    if (this.closed) {
      throw new SessionError("closed", "voice session is closed", false);
    }
    const speaker = this.deps.speaker;
    if (speaker === undefined) {
      throw new SessionError(
        "speech-failed",
        "no speech synthesizer was configured for voice.speak()",
        false,
      );
    }
    if (this.state === "muted" || this.state === "error" || this.state === "user-speaking") {
      throw new SessionError(
        "speech-failed",
        `cannot speak while the voice session is ${this.state}`,
      );
    }
    if (this.isWaitingForWake()) {
      throw new SessionError(
        "speech-failed",
        "cannot speak while always-on is waiting for the wake phrase",
      );
    }
    if (options.signal?.aborted === true) {
      return { spokenText: "", heardText: "", interrupted: true };
    }
    if (this.activeSpeech !== null) {
      this.stopActiveSpeech("cancelled", true);
    }
    this.pendingBarge = null;
    this.preRoll = [];
    this.preRollSamples = 0;
    this.speechOnsetMs = 0;
    const player = this.ensurePlayer();
    this.transition("agent-speaking");
    this.armWakeQuietTimer();
    const speech: ActiveSpeech = {
      player,
      speaker,
      interrupted: false,
      reason: null,
      snapshot: null,
      replySignal: this.lastTurnAbort,
    };
    this.activeSpeech = speech;
    const onExternalAbort = (): void => {
      if (this.activeSpeech !== speech) return;
      this.stopActiveSpeech("cancelled", true);
      if (!this.closed && this.state === "agent-speaking") {
        this.transition("listening");
      }
    };
    // Quiet timeout can fire during a long reply; armWakeQuietTimer starts the clock.
    options.signal?.addEventListener("abort", onExternalAbort, { once: true });
    try {
      const snapshot = await player.play(speaker, text, {
        ...(options.voice === undefined ? {} : { voice: options.voice }),
        ...(options.language === undefined ? {} : { language: options.language }),
        ...(options.cleanup === undefined ? {} : { cleanup: options.cleanup }),
      });
      const finalSnapshot =
        this.activeSpeech === speech
          ? snapshot
          : speech.snapshot ?? snapshot;
      const spokenText = this.spokenFor(speech, finalSnapshot);
      if (this.activeSpeech === speech) {
        this.activeSpeech = null;
        this.lastHeardText = finalSnapshot.heardText;
        this.lastSpokenText = spokenText;
        this.rememberSpoken(spokenText);
        if (!this.closed && this.state === "agent-speaking") {
          this.transition("listening");
        } else {
          this.armWakeQuietTimer();
        }
      }
      return {
        spokenText,
        heardText: finalSnapshot.heardText,
        interrupted: speech.interrupted,
      };
    } catch (error) {
      if (this.activeSpeech === speech) this.activeSpeech = null;
      if (!speech.interrupted && !this.closed) {
        const failure =
          error instanceof SessionError
            ? error
            : new SessionError(
                "speech-failed",
                error instanceof Error ? error.message : String(error),
                true,
              );
        this.setError(failure);
        throw failure;
      }
      const snapshot = speech.snapshot ?? player.getState();
      return {
        spokenText: this.spokenFor(speech, snapshot),
        heardText: snapshot.heardText,
        interrupted: speech.interrupted,
      };
    } finally {
      options.signal?.removeEventListener("abort", onExternalAbort);
    }
  }

  private ensurePlayer(): SpeechPlayer {
    if (this.player === null) {
      this.player = new SpeechPlayer();
    }
    return this.player;
  }

  private stopActiveSpeech(
    reason: VoiceInterruptedReason,
    emitInterrupted: boolean,
  ): SpeechPlayerSnapshot | null {
    const speech = this.activeSpeech;
    if (speech === null) return null;
    this.activeSpeech = null;
    speech.interrupted = true;
    speech.reason = reason;
    let snapshot: SpeechPlayerSnapshot;
    try {
      snapshot = speech.player.stop();
    } catch {
      snapshot = speech.player.getState();
    }
    speech.snapshot = snapshot;
    const spokenText = this.spokenFor(speech, snapshot);
    this.lastHeardText = snapshot.heardText;
    this.lastSpokenText = spokenText;
    this.rememberSpoken(spokenText);
    speech.replySignal?.abort();
    this.pendingBarge = null;
    this.preRoll = [];
    this.preRollSamples = 0;
    this.speechOnsetMs = 0;
    if (emitInterrupted) {
      this.deps.emit("interrupted", {
        spokenText,
        heardText: snapshot.heardText,
        reason,
      });
    }
    return snapshot;
  }

  private spokenFor(speech: ActiveSpeech, snapshot: SpeechPlayerSnapshot): string {
    const fromSpeaker = speech.speaker.spokenText;
    if (fromSpeaker !== undefined && fromSpeaker.length >= snapshot.spokenText.length) {
      return fromSpeaker;
    }
    return snapshot.spokenText;
  }

  private pushConversationFrame(frame: VoicePcmFrame): void {
    if (
      this.state !== "listening" &&
      this.state !== "user-speaking" &&
      this.state !== "agent-speaking"
    ) {
      return;
    }
    if (this.state === "listening") {
      const durationMs = frameDurationMs(frame);
      const voiced = frameRms(frame.samples) >= this.deps.conversation.speechThreshold;
      this.pushPreRoll(frame.samples);
      if (!voiced) {
        this.speechOnsetMs = 0;
        return;
      }
      this.speechOnsetMs += durationMs;
      if (this.speechOnsetMs >= this.deps.conversation.speechStartMs) {
        const chunks = this.preRoll.slice();
        const sampleCount = this.preRollSamples;
        const onsetMs = this.speechOnsetMs;
        this.preRoll = [];
        this.preRollSamples = 0;
        this.speechOnsetMs = 0;
        this.startConversationTurn(chunks, sampleCount, onsetMs, onsetMs, false);
      }
      return;
    }
    if (this.state === "user-speaking") {
      this.appendConversationFrame(frame);
      return;
    }
    // Agent-speaking: detect speech over playback and pause immediately.
    if (this.pendingBarge === null) {
      this.pushPreRoll(frame.samples);
      const voiced = frameRms(frame.samples) >= this.deps.conversation.speechThreshold;
      if (!voiced) {
        this.speechOnsetMs = 0;
        return;
      }
      const durationMs = frameDurationMs(frame);
      const player = this.activeSpeech?.player ?? this.player;
      if (player !== null) {
        const state = player.getState().state;
        if (state === "playing" || state === "loading" || state === "blocked") {
          const frameAt = this.deps.scheduler.now();
          player.pause();
          this.counters.lastBargeInPauseLatencyMs = this.deps.scheduler.now() - frameAt;
        }
      }
      const chunks = this.preRoll.slice();
      const sampleCount = this.preRollSamples;
      this.preRoll = [];
      this.preRollSamples = 0;
      this.speechOnsetMs = 0;
      const pending: PendingBarge = {
        chunks,
        sampleCount,
        elapsedMs: durationMs,
        voicedMs: durationMs,
        silenceMs: 0,
        startedAt: this.deps.scheduler.now(),
      };
      this.pendingBarge = pending;
      this.clearWakeQuietTimer();
      if (pending.voicedMs >= this.deps.conversation.speechStartMs) {
        this.startBargeTurnFromPending(pending);
      }
      return;
    }
    const pending = this.pendingBarge;
    const durationMs = frameDurationMs(frame);
    const samples = frame.samples.slice();
    pending.chunks.push(samples);
    pending.sampleCount += samples.length;
    pending.elapsedMs += durationMs;
    if (pending.elapsedMs >= this.deps.conversation.maxTurnMs && this.deps.conversation.maxTurnMs > 0) {
      this.pendingBarge = null;
      this.resumeAfterFalseAlarm();
      return;
    }
    if (frameRms(frame.samples) >= this.deps.conversation.speechThreshold) {
      pending.voicedMs += durationMs;
      pending.silenceMs = 0;
      if (pending.voicedMs >= this.deps.conversation.speechStartMs) {
        this.startBargeTurnFromPending(pending);
      }
    } else {
      pending.silenceMs += durationMs;
      if (
        pending.silenceMs >= Math.max(1, this.deps.conversation.speechStartMs) ||
        pending.elapsedMs >= this.deps.conversation.maxTurnMs
      ) {
        this.pendingBarge = null;
        this.resumeAfterFalseAlarm();
      }
    }
  }

  private startBargeTurnFromPending(pending: PendingBarge): void {
    if (this.pendingBarge !== pending) return;
    this.pendingBarge = null;
    this.startConversationTurn(
      pending.chunks,
      pending.sampleCount,
      pending.elapsedMs,
      pending.voicedMs,
      true,
      false,
      pending.startedAt,
    );
  }

  private startConversationTurn(
    chunks: Float32Array[],
    sampleCount: number,
    elapsedMs: number,
    voicedMs: number,
    bargeIn: boolean,
    wakeCheck = false,
    bargeInStartedAt = 0,
  ): void {
    const turn: ConversationTurn = {
      phase: "recording",
      contentStarted: false,
      wakeCheck,
      bargeIn,
      bargeInConfirmed: !bargeIn,
      bargeInStartedAt,
      abort: new AbortController(),
      turnAbort: new AbortController(),
      liveAbort: new AbortController(),
      chunks,
      sampleCount,
      liveQueue: null,
      liveTask: null,
      elapsedMs,
      voicedMs,
      speechMs: voicedMs,
      silenceMs: 0,
      silenceReached: false,
      extraWaitMs: 0,
      eouProbability: undefined,
      eouSupported: false,
      endOfTurnTimer: null,
      maxTurnTimer: null,
      lastLiveUpdate: null,
    };
    this.conversationTurn = turn;
    this.clearWakeQuietTimer();
    if (!wakeCheck && this.state !== "user-speaking") this.transition("user-speaking");
    if (!wakeCheck) this.startConversationLive(turn);
    const maxTurnMs = this.deps.conversation.maxTurnMs;
    if (Number.isFinite(maxTurnMs) && maxTurnMs > 0) {
      turn.maxTurnTimer = this.schedule(() => {
        turn.maxTurnTimer = null;
        if (this.isConversationActive(turn) && turn.phase === "recording") {
          void this.finishConversationTurn(turn);
        }
      }, maxTurnMs);
    }
  }

  private appendConversationFrame(frame: VoicePcmFrame): void {
    const turn = this.conversationTurn;
    if (turn === null || turn.phase !== "recording") return;
    const samples = frame.samples.slice();
    const startMs = Math.round((turn.sampleCount * 1000) / SAMPLE_RATE);
    turn.sampleCount += samples.length;
    turn.chunks.push(samples);
    if (turn.liveQueue !== null) {
      const endMs = Math.round((turn.sampleCount * 1000) / SAMPLE_RATE);
      turn.liveQueue.push({
        samples: samples.slice(),
        sampleRate: SAMPLE_RATE,
        startMs,
        endMs,
        streamId: 0,
        channelIndex: 0,
      });
    }
    const durationMs = frameDurationMs(frame);
    const voiced = frameRms(frame.samples) >= this.deps.conversation.speechThreshold;
    turn.elapsedMs += durationMs;
    if (voiced) {
      turn.voicedMs += durationMs;
      turn.speechMs += durationMs;
      turn.silenceMs = 0;
      if (turn.silenceReached) {
        turn.silenceReached = false;
        turn.extraWaitMs = 0;
        turn.eouProbability = undefined;
        this.clearConversationTimer(turn, "endOfTurnTimer");
      }
    } else {
      turn.silenceMs += durationMs;
      if (turn.silenceReached) turn.extraWaitMs += durationMs;
    }
    if (
      this.deps.conversation.maxTurnMs > 0 &&
      turn.elapsedMs >= this.deps.conversation.maxTurnMs
    ) {
      void this.finishConversationTurn(turn);
      return;
    }
    if (
      turn.bargeIn &&
      !turn.bargeInConfirmed &&
      turn.voicedMs >= this.deps.conversation.bargeInConfirmMs &&
      turn.lastLiveUpdate !== null &&
      turn.lastLiveUpdate.text.trim().length > 0 &&
      !this.isEchoText(turn.lastLiveUpdate.text) &&
      !this.isBackchannelCandidate(turn.lastLiveUpdate.text)
    ) {
      this.confirmBargeIn(turn);
      this.emitTranscript(turn.lastLiveUpdate);
    }
    if (
      !turn.silenceReached &&
      turn.silenceMs >= this.deps.conversation.silenceMs
    ) {
      turn.silenceReached = true;
      turn.extraWaitMs = 0;
      if (turn.wakeCheck) {
        void this.finishConversationTurn(turn);
        return;
      }
      this.maybeFinishOnEndOfTurn(turn);
      return;
    }
    if (turn.silenceReached) {
      if (turn.wakeCheck) {
        void this.finishConversationTurn(turn);
        return;
      }
      if (this.isHighEndOfTurn(turn)) {
        void this.finishConversationTurn(turn);
        return;
      }
      if (this.transcriberWaitsForEndOfTurn()) {
        if (turn.extraWaitMs >= this.deps.conversation.endOfTurnWaitMs) {
          void this.finishConversationTurn(turn);
        }
      } else {
        void this.finishConversationTurn(turn);
      }
    }
  }

  private startConversationLive(turn: ConversationTurn): void {
    const streamFn = this.deps.transcriber.transcribeStream;
    if (typeof streamFn !== "function") return;
    const queue = new AsyncFrameQueue();
    turn.liveQueue = queue;
    let offset = 0;
    for (const chunk of turn.chunks) {
      const startMs = Math.round((offset * 1000) / SAMPLE_RATE);
      offset += chunk.length;
      const endMs = Math.round((offset * 1000) / SAMPLE_RATE);
      queue.push({
        samples: chunk.slice(),
        sampleRate: SAMPLE_RATE,
        startMs,
        endMs,
        streamId: 0,
        channelIndex: 0,
      });
    }
    let iterable: AsyncIterable<VoiceTranscriptUpdate>;
    this.counters.transcriberCalls += 1;
    this.counters.activeTranscriptions += 1;
    try {
      iterable = streamFn.call(this.deps.transcriber, queue, {
        signal: turn.liveAbort.signal,
      });
    } catch {
      this.counters.activeTranscriptions -= 1;
      turn.liveQueue = null;
      return;
    }
    turn.liveTask = this.consumeConversationLive(turn, iterable);
  }

  private async consumeConversationLive(
    turn: ConversationTurn,
    iterable: AsyncIterable<VoiceTranscriptUpdate>,
  ): Promise<void> {
    try {
      for await (const update of iterable) {
        if (!this.isConversationActive(turn) || turn.liveAbort.signal.aborted) break;
        this.handleConversationLiveUpdate(turn, update);
      }
    } catch {
      // Live partials are best-effort; the full pass remains authoritative.
    } finally {
      this.counters.activeTranscriptions = Math.max(
        0,
        this.counters.activeTranscriptions - 1,
      );
    }
  }

  private handleConversationLiveUpdate(
    turn: ConversationTurn,
    update: VoiceTranscriptUpdate,
  ): void {
    if (
      update.endOfTurn === true ||
      (typeof update.endOfTurnProbability === "number" &&
        Number.isFinite(update.endOfTurnProbability))
    ) {
      turn.eouSupported = true;
      if (typeof update.endOfTurnProbability === "number" && Number.isFinite(update.endOfTurnProbability)) {
        turn.eouProbability = update.endOfTurnProbability;
      } else if (update.endOfTurn === true) {
        turn.eouProbability = 1;
      }
    }
    const text = typeof update.text === "string" ? update.text : "";
    if (text.trim().length > 0) {
      turn.lastLiveUpdate = update;
    }
    if (text.trim().length > 0) {
      if (this.isEchoText(text)) {
        // Hold possible echo until the full utterance shows divergence or confirms echo.
      } else if (turn.bargeIn && !turn.bargeInConfirmed) {
        if (this.isBackchannelCandidate(text)) {
          // Wait for the utterance to end so "mm" can become "mm-hm" or longer speech.
        } else if (turn.voicedMs >= this.deps.conversation.bargeInConfirmMs) {
          this.confirmBargeIn(turn);
          this.emitTranscript(update);
        }
      } else if (turn.bargeIn && turn.bargeInConfirmed) {
        if (!this.isBackchannelCandidate(text)) {
          this.beginConversationTurnContent(turn);
          this.emitTranscript(update);
        }
      } else if (!this.isBackchannelCandidate(text)) {
        this.beginConversationTurnContent(turn);
        this.emitTranscript(update);
      }
    }
    if (turn.silenceReached) this.maybeFinishOnEndOfTurn(turn);
  }

  private maybeFinishOnEndOfTurn(turn: ConversationTurn): void {
    if (!this.isConversationActive(turn) || turn.phase !== "recording") return;
    if (!turn.silenceReached) return;
    if (this.isHighEndOfTurn(turn)) {
      void this.finishConversationTurn(turn);
      return;
    }
    if (!this.transcriberWaitsForEndOfTurn()) {
      void this.finishConversationTurn(turn);
      return;
    }
    if (
      turn.lastLiveUpdate !== null &&
      this.isBackchannelText(turn.lastLiveUpdate.text)
    ) {
      void this.finishConversationTurn(turn);
      return;
    }
    if (turn.extraWaitMs >= this.deps.conversation.endOfTurnWaitMs) {
      void this.finishConversationTurn(turn);
      return;
    }
    if (turn.endOfTurnTimer === null) {
      const remaining = Math.max(
        0,
        this.deps.conversation.endOfTurnWaitMs - turn.extraWaitMs,
      );
      turn.endOfTurnTimer = this.schedule(() => {
        turn.endOfTurnTimer = null;
        if (this.isConversationActive(turn) && turn.phase === "recording") {
          void this.finishConversationTurn(turn);
        }
      }, remaining);
    }
  }

  private transcriberWaitsForEndOfTurn(): boolean {
    if (typeof this.deps.transcriber.transcribeStream !== "function") return false;
    if (this.deps.transcriber.supportsEndOfTurn === false) return false;
    return true;
  }

  private isHighEndOfTurn(turn: ConversationTurn): boolean {
    return (
      turn.eouProbability !== undefined &&
      turn.eouProbability >= this.deps.conversation.endOfTurnThreshold
    );
  }

  private async finishConversationTurn(turn: ConversationTurn): Promise<void> {
    if (!this.isConversationActive(turn) || turn.phase !== "recording") return;
    turn.phase = "finishing";
    const startedAt = this.deps.scheduler.now();
    this.clearConversationTimer(turn, "endOfTurnTimer");
    this.clearConversationTimer(turn, "maxTurnTimer");
    if (turn.wakeCheck) {
      await this.finishWakeTurn(turn, startedAt);
      return;
    }
    turn.liveQueue?.close();
    if (turn.liveTask !== null) {
      turn.liveAbort.abort();
      try {
        await turn.liveTask;
      } catch {
        // Ignore failed/cancelled live partials.
      }
    }
    if (!this.isConversationActive(turn)) return;
    const unconfirmedBarge = turn.bargeIn && !turn.bargeInConfirmed;
    if (!unconfirmedBarge && this.state === "user-speaking") {
      this.transition("thinking");
    }
    const samples = concatChunks(turn.chunks);
    if (samples.length === 0) {
      this.conversationTurn = null;
      if (unconfirmedBarge) this.resumeAfterFalseAlarm();
      else if (this.state === "thinking") this.transition("listening");
      else this.armWakeQuietTimer();
      return;
    }
    try {
      this.counters.transcriberCalls += 1;
      this.counters.activeTranscriptions += 1;
      let result: VoiceTranscriptionResult;
      try {
        result = await this.deps.transcriber.transcribe(samples, {
          signal: turn.abort.signal,
          ...(this.wakePhrase === null ? {} : { terms: [this.wakePhrase] }),
          onUpdate: (update) => {
            if (!this.isConversationActive(turn) || turn.abort.signal.aborted) return;
            if (unconfirmedBarge) {
              if (typeof update.text === "string" && update.text.trim().length > 0) {
                turn.lastLiveUpdate = update;
              }
              return;
            }
            if (this.isBackchannelCandidate(update.text)) return;
            this.beginConversationTurnContent(turn);
            this.emitTranscript(update);
          },
        });
      } finally {
        this.counters.activeTranscriptions = Math.max(
          0,
          this.counters.activeTranscriptions - 1,
        );
      }
      if (!this.isConversationActive(turn) || turn.abort.signal.aborted) return;
      const normalized = normalizeResult(result);
      const finalText = normalized.text.trim();
      if (unconfirmedBarge) {
        if (this.isBackchannelResult(turn, finalText)) {
          this.conversationTurn = null;
          this.emitBackchannel(finalText, true);
          this.resumeAfterFalseAlarm();
          return;
        }
        if (
          turn.voicedMs < this.deps.conversation.bargeInConfirmMs ||
          finalText.length === 0 ||
          this.isEchoText(finalText)
        ) {
          this.conversationTurn = null;
          this.resumeAfterFalseAlarm();
          return;
        }
        this.confirmBargeIn(turn);
        if (this.state === "user-speaking") this.transition("thinking");
      } else if (!turn.bargeIn) {
        if (this.isBackchannelResult(turn, finalText)) {
          this.conversationTurn = null;
          this.emitBackchannel(finalText, false);
          if (this.state === "thinking") this.transition("listening");
          else this.armWakeQuietTimer();
          return;
        }
        if (finalText.length === 0 || this.isEchoText(finalText)) {
          this.conversationTurn = null;
          if (this.state === "thinking") this.transition("listening");
          else this.armWakeQuietTimer();
          return;
        }
      }
      this.conversationTurn = null;
      this.beginConversationTurnContent(turn);
      this.lastTurnAbort = turn.turnAbort;
      this.counters.turnCount += 1;
      this.counters.lastTurnLatencyMs = this.deps.scheduler.now() - startedAt;
      this.emitTranscript({ ...normalized, text: normalized.text, final: true });
      this.deps.emit("turn", {
        text: normalized.text,
        final: true,
        result: normalized,
        signal: turn.turnAbort.signal,
      });
      if (this.state === "thinking") this.transition("listening");
      else this.armWakeQuietTimer();
    } catch (error) {
      if (!this.isConversationActive(turn) || turn.abort.signal.aborted) return;
      const failure =
        error instanceof SessionError
          ? error
          : new SessionError(
              "transcription-failed",
              error instanceof Error ? error.message : String(error),
              true,
            );
      this.setError(failure);
    }
  }

  private async finishWakeTurn(
    turn: ConversationTurn,
    startedAt: number,
  ): Promise<void> {
    const detector = this.wakeDetector ?? this.deps.transcriber;
    const phrase = this.wakePhrase;
    if (detector === undefined || phrase === null) {
      this.conversationTurn = null;
      return;
    }
    const samples = concatChunks(turn.chunks);
    if (samples.length === 0) {
      this.conversationTurn = null;
      return;
    }
    this.counters.wakeAttempts += 1;
    this.counters.wakeDetectorCalls += 1;
    this.counters.activeTranscriptions += 1;
    try {
      const result = await detector.transcribe(samples, {
        signal: turn.abort.signal,
        terms: [phrase],
      });
      if (!this.isConversationActive(turn) || turn.abort.signal.aborted) return;
      this.conversationTurn = null;
      this.preRoll = [];
      this.preRollSamples = 0;
      this.speechOnsetMs = 0;
      const text = normalizeResult(result).text.trim();
      if (!matchesWakePhrase(text, phrase)) return;
      this.counters.wakeDetections += 1;
      this.counters.lastWakeDetectionLatencyMs = this.deps.scheduler.now() - startedAt;
      this.wakeAwake = true;
      this.transcript = "";
      this.lastTranscriptText = null;
      this.lastTranscriptFinal = false;
      this.emitWake("phrase", text);
      this.armWakeQuietTimer();
    } catch (error) {
      if (!this.isConversationActive(turn) || turn.abort.signal.aborted) return;
      const failure =
        error instanceof SessionError
          ? error
          : new SessionError(
              "transcription-failed",
              `wake detection failed: ${error instanceof Error ? error.message : String(error)}`,
              true,
            );
      this.setError(failure);
    } finally {
      this.counters.activeTranscriptions = Math.max(
        0,
        this.counters.activeTranscriptions - 1,
      );
    }
  }

  private beginConversationTurnContent(turn: ConversationTurn): void {
    if (turn.contentStarted) return;
    turn.contentStarted = true;
    if (!turn.bargeIn) {
      this.lastTurnAbort?.abort();
      this.lastTurnAbort = null;
    }
    this.transcript = "";
    this.lastTranscriptText = null;
    this.lastTranscriptFinal = false;
  }

  private confirmBargeIn(turn: ConversationTurn): void {
    if (turn.bargeInConfirmed) return;
    turn.bargeInConfirmed = true;
    this.counters.bargeInCount += 1;
    this.counters.lastBargeInConfirmLatencyMs =
      this.deps.scheduler.now() - turn.bargeInStartedAt;
    this.stopActiveSpeech("barge-in", true);
    this.beginConversationTurnContent(turn);
  }

  private resumeAfterFalseAlarm(): void {
    this.preRoll = [];
    this.preRollSamples = 0;
    this.speechOnsetMs = 0;
    const player = this.activeSpeech?.player ?? this.player;
    if (this.activeSpeech !== null && player !== null) {
      void player.resume().catch(() => undefined);
      if (this.state === "user-speaking" || this.state === "thinking") {
        this.transition("agent-speaking");
      }
      this.armWakeQuietTimer();
      return;
    }
    if (this.state === "user-speaking" || this.state === "thinking") {
      this.transition("listening");
    }
    this.armWakeQuietTimer();
  }

  private isConversationActive(turn: ConversationTurn): boolean {
    return (
      this.conversationTurn === turn &&
      !turn.abort.signal.aborted &&
      !this.closed
    );
  }

  private cancelConversationState(): void {
    this.pendingBarge = null;
    this.preRoll = [];
    this.preRollSamples = 0;
    this.speechOnsetMs = 0;
    const turn = this.conversationTurn;
    if (turn !== null) this.cancelConversationTurn(turn);
  }

  private cancelConversationTurn(turn: ConversationTurn): void {
    if (this.conversationTurn === turn) this.conversationTurn = null;
    this.clearConversationTimer(turn, "endOfTurnTimer");
    this.clearConversationTimer(turn, "maxTurnTimer");
    turn.liveQueue?.close();
    turn.liveAbort.abort();
    turn.abort.abort();
    turn.turnAbort.abort();
  }

  private clearConversationTimer(
    turn: ConversationTurn,
    key: "endOfTurnTimer" | "maxTurnTimer",
  ): void {
    const handle = turn[key];
    if (handle !== null) {
      this.clearTimer(handle);
      turn[key] = null;
    }
  }

  private emitBackchannel(text: string, overAgent: boolean): void {
    this.deps.emit("backchannel", { text, overAgent });
  }

  private isBackchannelCandidate(text: string): boolean {
    const backchannels = this.deps.conversation.backchannels;
    if (backchannels === false) return false;
    const tokens = speechTokens(text);
    if (tokens.length === 0) return false;
    for (const phrase of backchannels) {
      const target = speechTokens(phrase);
      if (target.length < tokens.length) continue;
      if (tokens.every((token, index) => target[index] === token)) return true;
    }
    return false;
  }

  private isBackchannelText(text: string): boolean {
    const backchannels = this.deps.conversation.backchannels;
    if (backchannels === false) return false;
    const normalized = speechTokens(text).join(" ");
    if (normalized.length === 0) return false;
    return backchannels.some((phrase) => speechTokens(phrase).join(" ") === normalized);
  }

  private isBackchannelResult(turn: ConversationTurn, text: string): boolean {
    return (
      this.deps.conversation.backchannelMaxMs >= 0 &&
      turn.speechMs <= this.deps.conversation.backchannelMaxMs &&
      this.isBackchannelText(text)
    );
  }

  private isEchoText(text: string): boolean {
    const config = this.deps.conversation;
    if (!config.echoSuppression) return false;
    const input = speechTokens(text);
    if (input.length < Math.max(1, config.echoMinWords)) return false;
    const now = this.deps.scheduler.now();
    const candidates: string[] = [];
    if (this.activeSpeech !== null) {
      const spoken = this.activeSpeech.player.getState().spokenText;
      if (spoken.length > 0) candidates.push(spoken);
      const fromSpeaker = this.activeSpeech.speaker.spokenText;
      if (fromSpeaker !== undefined && fromSpeaker.length > 0) candidates.push(fromSpeaker);
    }
    for (const entry of this.recentSpeech) {
      if (now - entry.at <= config.echoSuppressionWindowMs) {
        candidates.push(entry.text);
      }
    }
    if (candidates.length === 0) return false;
    return candidates.some(
      (candidate) =>
        bestWindowSimilarity(input, speechTokens(candidate)) >=
        config.echoSimilarityThreshold,
    );
  }

  private rememberSpoken(text: string): void {
    const config = this.deps.conversation;
    if (!config.echoSuppression || config.echoSuppressionWindowMs <= 0) return;
    const trimmed = text.trim();
    if (trimmed.length === 0) return;
    const now = this.deps.scheduler.now();
    this.recentSpeech = this.recentSpeech
      .filter((entry) => now - entry.at <= config.echoSuppressionWindowMs)
      .slice(-4);
    const last = this.recentSpeech.at(-1);
    if (last?.text === trimmed) {
      last.at = now;
    } else {
      this.recentSpeech.push({ text: trimmed, at: now });
    }
  }

  private startTurn(): boolean {
    if (this.state !== "listening" || this.activeTurn !== null) return false;
    const turn: Turn = {
      phase: "pressing",
      abort: new AbortController(),
      turnAbort: new AbortController(),
      liveAbort: new AbortController(),
      chunks: this.preRoll.slice(),
      sampleCount: this.preRollSamples,
      minPressTimer: null,
      releaseTimer: null,
      liveQueue: null,
      liveTask: null,
    };
    this.preRoll = [];
    this.preRollSamples = 0;
    this.activeTurn = turn;
    this.transition("user-speaking");
    const delay = Math.max(0, this.deps.minPressMs);
    if (delay === 0) {
      this.beginLive(turn);
    } else {
      turn.minPressTimer = this.schedule(() => {
        turn.minPressTimer = null;
        this.beginLive(turn);
      }, delay);
    }
    return true;
  }

  private endTurn(): void {
    const turn = this.activeTurn;
    if (turn === null) return;
    if (turn.phase === "pressing") {
      this.rejectTap(turn);
      return;
    }
    if (turn.phase !== "recording") return;
    turn.phase = "releasing";
    const tail = Math.max(0, this.deps.releaseTailMs);
    if (tail === 0) {
      void this.finishTurn(turn);
      return;
    }
    turn.releaseTimer = this.schedule(() => {
      turn.releaseTimer = null;
      void this.finishTurn(turn);
    }, tail);
  }

  private rejectTap(turn: Turn): void {
    if (turn.minPressTimer !== null) {
      this.clearTimer(turn.minPressTimer);
      turn.minPressTimer = null;
    }
    if (turn.releaseTimer !== null) {
      this.clearTimer(turn.releaseTimer);
      turn.releaseTimer = null;
    }
    turn.liveQueue?.close();
    turn.liveAbort.abort();
    turn.abort.abort();
    turn.turnAbort.abort();
    if (this.activeTurn === turn) this.activeTurn = null;
    this.preRoll = [];
    this.preRollSamples = 0;
    if (this.state === "user-speaking") this.transition("listening");
  }

  private beginLive(turn: Turn): void {
    if (!this.isActive(turn) || turn.phase !== "pressing") return;
    turn.phase = "recording";
    this.transcript = "";
    this.lastTranscriptText = null;
    this.lastTranscriptFinal = false;
    const streamFn = this.deps.transcriber.transcribeStream;
    if (typeof streamFn !== "function") return;
    const queue = new AsyncFrameQueue();
    turn.liveQueue = queue;
    let offset = 0;
    for (const chunk of turn.chunks) {
      const startMs = Math.round((offset * 1000) / SAMPLE_RATE);
      offset += chunk.length;
      const endMs = Math.round((offset * 1000) / SAMPLE_RATE);
      queue.push({
        samples: chunk.slice(),
        sampleRate: SAMPLE_RATE,
        startMs,
        endMs,
        streamId: 0,
        channelIndex: 0,
      });
    }
    let iterable: AsyncIterable<VoiceTranscriptUpdate>;
    this.counters.transcriberCalls += 1;
    this.counters.activeTranscriptions += 1;
    try {
      iterable = streamFn.call(this.deps.transcriber, queue, {
        signal: turn.liveAbort.signal,
      });
    } catch {
      this.counters.activeTranscriptions = Math.max(
        0,
        this.counters.activeTranscriptions - 1,
      );
      return;
    }
    turn.liveTask = this.consumeLive(turn, iterable);
  }

  private async consumeLive(
    turn: Turn,
    iterable: AsyncIterable<VoiceTranscriptUpdate>,
  ): Promise<void> {
    try {
      for await (const update of iterable) {
        if (!this.isActive(turn) || turn.liveAbort.signal.aborted) break;
        this.emitTranscript(update);
      }
    } catch {
      // Live partials are best-effort; the full pass on release is authoritative.
    } finally {
      this.counters.activeTranscriptions = Math.max(
        0,
        this.counters.activeTranscriptions - 1,
      );
    }
  }

  private async finishTurn(turn: Turn): Promise<void> {
    if (!this.isActive(turn) || turn.phase === "finishing") return;
    turn.phase = "finishing";
    const startedAt = this.deps.scheduler.now();
    if (this.state === "user-speaking") this.transition("thinking");
    turn.liveQueue?.close();
    if (turn.liveTask !== null) {
      turn.liveAbort.abort();
      try {
        await turn.liveTask;
      } catch {
        // Ignore failed/cancelled live partials.
      }
    }
    if (!this.isActive(turn)) return;
    const samples = concatChunks(turn.chunks);
    if (samples.length === 0) {
      this.activeTurn = null;
      turn.turnAbort.abort();
      if (this.state === "thinking") this.transition("listening");
      return;
    }
    try {
      this.counters.transcriberCalls += 1;
      this.counters.activeTranscriptions += 1;
      let result: VoiceTranscriptionResult;
      try {
        result = await this.deps.transcriber.transcribe(samples, {
          signal: turn.abort.signal,
          ...(this.wakePhrase === null ? {} : { terms: [this.wakePhrase] }),
          onUpdate: (update) => {
            if (!this.isActive(turn) || turn.abort.signal.aborted) return;
            this.emitTranscript(update);
          },
        });
      } finally {
        this.counters.activeTranscriptions = Math.max(
          0,
          this.counters.activeTranscriptions - 1,
        );
      }
      if (!this.isActive(turn) || turn.abort.signal.aborted) return;
      const normalized = normalizeResult(result);
      this.activeTurn = null;
      this.lastTurnAbort?.abort();
      this.lastTurnAbort = turn.turnAbort;
      this.counters.turnCount += 1;
      this.counters.lastTurnLatencyMs = this.deps.scheduler.now() - startedAt;
      this.emitTranscript({ ...normalized, text: normalized.text, final: true });
      this.deps.emit("turn", {
        text: normalized.text,
        final: true,
        result: normalized,
        signal: turn.turnAbort.signal,
      });
      if (this.state === "thinking") this.transition("listening");
    } catch (error) {
      if (!this.isActive(turn) || turn.abort.signal.aborted) return;
      const failure =
        error instanceof SessionError
          ? error
          : new SessionError(
              "transcription-failed",
              error instanceof Error ? error.message : String(error),
              true,
            );
      this.setError(failure);
    }
  }

  private isActive(turn: Turn): boolean {
    return this.activeTurn === turn && !turn.abort.signal.aborted && !this.closed;
  }

  private cancelActiveTurn(): void {
    const turn = this.activeTurn;
    if (turn === null) return;
    this.activeTurn = null;
    if (turn.minPressTimer !== null) {
      this.clearTimer(turn.minPressTimer);
      turn.minPressTimer = null;
    }
    if (turn.releaseTimer !== null) {
      this.clearTimer(turn.releaseTimer);
      turn.releaseTimer = null;
    }
    turn.liveQueue?.close();
    turn.liveAbort.abort();
    turn.abort.abort();
    turn.turnAbort.abort();
  }

  private pushPreRoll(samples: Float32Array): void {
    const maxSamples = Math.max(
      0,
      Math.round((Math.max(0, this.deps.preRollMs) * SAMPLE_RATE) / 1000),
    );
    if (maxSamples === 0) {
      this.preRoll = [];
      this.preRollSamples = 0;
      return;
    }
    this.preRoll.push(samples.slice());
    this.preRollSamples += samples.length;
    while (this.preRollSamples > maxSamples && this.preRoll.length > 0) {
      const first = this.preRoll[0]!;
      const excess = this.preRollSamples - maxSamples;
      if (first.length <= excess) {
        this.preRoll.shift();
        this.preRollSamples -= first.length;
      } else {
        this.preRoll[0] = first.slice(excess);
        this.preRollSamples -= excess;
      }
    }
  }

  private emitTranscript(update: VoiceTranscriptUpdate): void {
    if (typeof update.text !== "string") return;
    const final = update.final === true;
    this.transcript = update.text;
    if (this.lastTranscriptText === update.text && this.lastTranscriptFinal === final) {
      return;
    }
    this.lastTranscriptText = update.text;
    this.lastTranscriptFinal = final;
    this.counters.transcriptEvents += 1;
    this.deps.emit("transcript", { text: update.text, final, update });
  }

  private transition(next: VoiceState, error: VoiceSessionError | null = null): void {
    const previous = this.state;
    const nextError = next === "error" ? error : null;
    if (previous === next && this.error === nextError) return;
    this.state = next;
    this.error = nextError;
    if (previous !== next) {
      this.deps.emit("state-change", { state: next, previous, mode: this.mode });
    }
    if (
      next === "listening" &&
      this.isWakeGated() &&
      this.wakeAwake &&
      this.conversationTurn === null &&
      this.activeTurn === null &&
      this.pendingBarge === null
    ) {
      this.armWakeQuietTimer();
    }
  }
}

function concatChunks(chunks: readonly Float32Array[]): Float32Array {
  let length = 0;
  for (const chunk of chunks) length += chunk.length;
  const output = new Float32Array(length);
  let offset = 0;
  for (const chunk of chunks) {
    output.set(chunk, offset);
    offset += chunk.length;
  }
  return output;
}

function normalizeResult(result: VoiceTranscriptionResult): VoiceTranscriptionResult {
  const text = typeof result?.text === "string" ? result.text : "";
  return { ...result, text };
}

function frameDurationMs(frame: VoicePcmFrame): number {
  const rate = frame.sampleRate > 0 ? frame.sampleRate : SAMPLE_RATE;
  return (frame.samples.length / rate) * 1000;
}

function normalizeWakePhrase(value: string | null | undefined): string | null {
  if (value === null || value === undefined) return null;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

function matchesWakePhrase(text: string, phrase: string): boolean {
  const input = speechTokens(text);
  const target = speechTokens(phrase);
  if (target.length === 0 || input.length < target.length) return false;
  for (let start = 0; start <= input.length - target.length; start++) {
    if (target.every((token, index) => input[start + index] === token)) return true;
  }
  return false;
}

function frameRms(samples: Float32Array): number {
  if (samples.length === 0) return 0;
  let sum = 0;
  for (let index = 0; index < samples.length; index++) {
    const value = samples[index] ?? 0;
    sum += value * value;
  }
  return Math.sqrt(sum / samples.length);
}

function speechTokens(text: string): string[] {
  return text
    .toLowerCase()
    .normalize("NFKC")
    .replace(/[^\p{L}\p{N}]+/gu, " ")
    .trim()
    .split(/\s+/)
    .filter((token) => token.length > 0);
}

function bestWindowSimilarity(input: readonly string[], target: readonly string[]): number {
  if (input.length === 0 || target.length === 0) return 0;
  if (target.length <= input.length) {
    const distance = editDistance(input, target);
    return 1 - distance / Math.max(input.length, target.length);
  }
  let best = 0;
  for (let start = 0; start <= target.length - input.length; start++) {
    const window = target.slice(start, start + input.length);
    const distance = editDistance(input, window);
    const similarity = 1 - distance / input.length;
    if (similarity > best) best = similarity;
  }
  return best;
}

function editDistance(left: readonly string[], right: readonly string[]): number {
  let previous = Array.from({ length: right.length + 1 }, (_, index) => index);
  for (let i = 1; i <= left.length; i++) {
    const current = [i];
    for (let j = 1; j <= right.length; j++) {
      const cost = left[i - 1] === right[j - 1] ? 0 : 1;
      current.push(
        Math.min(
          (previous[j] ?? 0) + 1,
          (current[j - 1] ?? 0) + 1,
          (previous[j - 1] ?? 0) + cost,
        ),
      );
    }
    previous = current;
  }
  return previous[right.length] ?? 0;
}
