/** Neutral voice-session state machine and push-to-talk turn handling. */

import type {
  PushToTalkActivation,
  VoiceErrorCode,
  VoiceMode,
  VoicePcmFrame,
  VoiceScheduler,
  VoiceSessionError,
  VoiceSessionEventMap,
  VoiceSessionState,
  VoiceState,
  VoiceTranscriber,
  VoiceTranscriptionResult,
  VoiceTranscriptUpdate,
} from "./voice-types";
import { VoiceSessionError as SessionError } from "./voice-types";

const SAMPLE_RATE = 16_000;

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
  liveAbort: AbortController;
  chunks: Float32Array[];
  sampleCount: number;
  minPressTimer: unknown;
  releaseTimer: unknown;
  liveQueue: AsyncFrameQueue | null;
  liveTask: Promise<void> | null;
}

export interface VoiceCoreDeps {
  transcriber: VoiceTranscriber;
  mode: VoiceMode;
  activation: PushToTalkActivation;
  preRollMs: number;
  releaseTailMs: number;
  minPressMs: number;
  scheduler: VoiceScheduler;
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
  private closed = false;
  private lastTranscriptText: string | null = null;
  private lastTranscriptFinal = false;

  public constructor(private readonly deps: VoiceCoreDeps) {
    this.mode = deps.mode;
  }

  public getState(): VoiceSessionState {
    return {
      state: this.state,
      mode: this.mode,
      muted: this.state === "muted",
      transcript: this.transcript,
      error: this.error,
    };
  }

  public get currentState(): VoiceState {
    return this.state;
  }

  public setMode(mode: VoiceMode): void {
    if (this.closed || mode === this.mode) return;
    const active = this.activeTurn !== null;
    if (active) this.cancelActiveTurn();
    if (active && (this.state === "user-speaking" || this.state === "thinking")) {
      this.transition("listening");
    }
    this.mode = mode;
    this.deps.emit("state-change", {
      state: this.state,
      previous: this.state,
      mode: this.mode,
    });
  }

  public beginListening(): void {
    if (this.closed) return;
    this.cancelActiveTurn();
    this.preRoll = [];
    this.preRollSamples = 0;
    this.transcript = "";
    this.lastTranscriptText = null;
    this.lastTranscriptFinal = false;
    this.transition("listening");
  }

  public resumeListening(): void {
    if (this.closed) return;
    this.cancelActiveTurn();
    this.preRoll = [];
    this.preRollSamples = 0;
    this.transition("listening");
  }

  public setMuted(): void {
    if (this.closed) return;
    this.cancelActiveTurn();
    this.preRoll = [];
    this.preRollSamples = 0;
    this.transition("muted");
  }

  public setIdle(): void {
    if (this.closed) return;
    this.cancelActiveTurn();
    this.preRoll = [];
    this.preRollSamples = 0;
    this.transition("idle");
  }

  public setError(error: VoiceSessionError): void {
    if (this.closed) return;
    this.cancelActiveTurn();
    this.preRoll = [];
    this.preRollSamples = 0;
    this.error = error;
    if (this.state !== "error") this.transition("error", error);
    this.deps.emit("error", error);
  }

  public fail(code: VoiceErrorCode, message: string, recoverable = true): VoiceSessionError {
    const error = new SessionError(code, message, recoverable);
    this.setError(error);
    return error;
  }

  public pushFrame(frame: VoicePcmFrame): void {
    if (this.closed || frame.samples.length === 0) return;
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
        startMs,
        endMs,
        streamId: 0,
        channelIndex: 0,
      });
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
    const hadTurn = this.activeTurn !== null;
    this.cancelActiveTurn();
    this.preRoll = [];
    this.preRollSamples = 0;
    if (hadTurn && (this.state === "user-speaking" || this.state === "thinking")) {
      this.transition("listening");
    }
  }

  public close(): void {
    if (this.closed) return;
    this.cancelActiveTurn();
    this.preRoll = [];
    this.preRollSamples = 0;
    if (this.state !== "idle") {
      const previous = this.state;
      this.state = "idle";
      this.error = null;
      this.deps.emit("state-change", { state: "idle", previous, mode: this.mode });
    }
    this.closed = true;
  }

  private startTurn(): boolean {
    if (this.state !== "listening" || this.activeTurn !== null) return false;
    this.transcript = "";
    this.lastTranscriptText = null;
    this.lastTranscriptFinal = false;
    const turn: Turn = {
      phase: "pressing",
      abort: new AbortController(),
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
      turn.minPressTimer = this.deps.scheduler.setTimeout(() => {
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
    turn.releaseTimer = this.deps.scheduler.setTimeout(() => {
      turn.releaseTimer = null;
      void this.finishTurn(turn);
    }, tail);
  }

  private rejectTap(turn: Turn): void {
    if (turn.minPressTimer !== null) {
      this.deps.scheduler.clearTimeout(turn.minPressTimer);
      turn.minPressTimer = null;
    }
    if (turn.releaseTimer !== null) {
      this.deps.scheduler.clearTimeout(turn.releaseTimer);
      turn.releaseTimer = null;
    }
    turn.liveQueue?.close();
    turn.liveAbort.abort();
    turn.abort.abort();
    if (this.activeTurn === turn) this.activeTurn = null;
    this.preRoll = [];
    this.preRollSamples = 0;
    if (this.state === "user-speaking") this.transition("listening");
  }

  private beginLive(turn: Turn): void {
    if (!this.isActive(turn) || turn.phase !== "pressing") return;
    turn.phase = "recording";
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
    try {
      iterable = streamFn.call(this.deps.transcriber, queue, {
        signal: turn.liveAbort.signal,
      });
    } catch {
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
    }
  }

  private async finishTurn(turn: Turn): Promise<void> {
    if (!this.isActive(turn) || turn.phase === "finishing") return;
    turn.phase = "finishing";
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
      if (this.state === "thinking") this.transition("listening");
      return;
    }
    try {
      const result = await this.deps.transcriber.transcribe(samples, {
        signal: turn.abort.signal,
        onUpdate: (update) => {
          if (!this.isActive(turn) || turn.abort.signal.aborted) return;
          this.emitTranscript(update);
        },
      });
      if (!this.isActive(turn) || turn.abort.signal.aborted) return;
      const normalized = normalizeResult(result);
      this.activeTurn = null;
      this.emitTranscript({ ...normalized, text: normalized.text, final: true });
      this.deps.emit("turn", { text: normalized.text, final: true, result: normalized });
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
      this.deps.scheduler.clearTimeout(turn.minPressTimer);
      turn.minPressTimer = null;
    }
    if (turn.releaseTimer !== null) {
      this.deps.scheduler.clearTimeout(turn.releaseTimer);
      turn.releaseTimer = null;
    }
    turn.liveQueue?.close();
    turn.liveAbort.abort();
    turn.abort.abort();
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
