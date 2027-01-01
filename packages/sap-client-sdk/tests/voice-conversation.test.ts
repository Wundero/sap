import { describe, expect, test } from "bun:test";
import { createBrowserSpeechSynthesizer, type BrowserSpeechSynthesisLike, type BrowserUtteranceLike } from "../src/browser-speech";
import { createLocalVoiceTranscriber } from "../src/local-entry";
import { createSpeechRegistry } from "../src/local-speech";
import { createServerSynthesizer } from "../src/server-speech";
import {
  SpeechPlayer,
  encodeWavPcm,
  streamSpeechSentences,
  type AudioBufferLike,
  type AudioBufferSourceLike,
  type AudioContextLike,
  type AudioParamLike,
  type GainNodeLike,
  type SpeechChunk,
  type SpeechPlayerSnapshot,
  type SpeechSynthesizer,
} from "../src/speech";
import { createVoiceSession } from "../src/voice";
import { createServerVoiceTranscriber } from "../src/voice-server";
import {
  type VoicePcmCapture,
  type VoicePcmFrame,
  type VoiceSessionEventMap,
  type VoiceSessionOptions,
  type VoiceTranscriber,
  type VoiceTranscriptionResult,
  type VoiceTranscriptUpdate,
} from "../src/voice-types";
import type { RecordingsClient } from "../src/recordings";

class FakeTrack {
  public readonly kind = "audio";
  public readyState: "live" | "ended" = "live";
  public stopCalls = 0;
  private readonly listeners = new Map<string, Set<() => void>>();

  public addEventListener(type: string, listener: () => void): void {
    let set = this.listeners.get(type);
    if (set === undefined) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(listener);
  }

  public removeEventListener(type: string, listener: () => void): void {
    this.listeners.get(type)?.delete(listener);
  }

  public stop(): void {
    this.stopCalls += 1;
    this.readyState = "ended";
  }
}

class FakeStream {
  public constructor(public readonly tracks: FakeTrack[]) {}
  public getAudioTracks(): FakeTrack[] {
    return this.tracks;
  }
  public getTracks(): FakeTrack[] {
    return this.tracks;
  }
}

class FakeCapture implements VoicePcmCapture {
  public started = 0;
  public stopped = 0;
  public paused = 0;
  public resumed = 0;
  private pausedState = false;

  public constructor(
    public readonly stream: MediaStream,
    private readonly onFrame: (frame: VoicePcmFrame) => void,
  ) {}

  public async start(): Promise<void> {
    this.started += 1;
  }

  public async stop(): Promise<void> {
    this.stopped += 1;
  }

  public async pause(): Promise<void> {
    this.paused += 1;
    this.pausedState = true;
  }

  public async resume(): Promise<void> {
    this.resumed += 1;
    this.pausedState = false;
  }

  public emit(samples: Float32Array): void {
    if (this.pausedState) return;
    this.onFrame({
      samples,
      sampleRate: 16_000,
      startMs: 0,
      endMs: Math.round((samples.length / 16_000) * 1000),
      streamId: 0,
      channelIndex: 0,
    });
  }
}

class FakeAudioParam implements AudioParamLike {
  value = 1;
  cancelScheduledValues(): void {}
  setValueAtTime(value: number): void {
    this.value = value;
  }
  linearRampToValueAtTime(value: number): void {
    this.value = value;
  }
}

class FakeGain implements GainNodeLike {
  gain = new FakeAudioParam();
  disconnected = false;
  connect(destination: unknown): unknown {
    return destination;
  }
  disconnect(): void {
    this.disconnected = true;
  }
}

class FakeSource implements AudioBufferSourceLike {
  buffer: AudioBufferLike | null = null;
  onended: (() => void) | null = null;
  stops: number[] = [];
  ended = false;
  endAt = 0;
  connect(destination: unknown): unknown {
    return destination;
  }
  disconnect(): void {}
  start(when = 0): void {
    this.endAt = when + (this.buffer?.duration ?? 0);
  }
  stop(when = 0): void {
    this.stops.push(when);
    this.ended = true;
  }
}

class FakeAudioContext implements AudioContextLike {
  currentTime = 0;
  state = "running";
  destination: unknown = { destination: true };
  sources: FakeSource[] = [];
  gains: FakeGain[] = [];
  resumes = 0;
  suspends = 0;

  createBuffer(_channels: number, length: number, sampleRate: number): AudioBufferLike {
    const data = new Float32Array(length);
    return { duration: length / sampleRate, getChannelData: () => data };
  }
  createBufferSource(): AudioBufferSourceLike {
    const source = new FakeSource();
    this.sources.push(source);
    return source;
  }
  createGain(): GainNodeLike {
    const gain = new FakeGain();
    this.gains.push(gain);
    return gain;
  }
  async resume(): Promise<void> {
    this.resumes += 1;
    this.state = "running";
  }
  async suspend(): Promise<void> {
    this.suspends += 1;
    this.state = "suspended";
  }
  async close(): Promise<void> {}
  advance(seconds: number): void {
    this.currentTime += seconds;
    for (const source of this.sources) {
      if (source.ended || source.onended === null) continue;
      if (source.endAt <= this.currentTime + 1e-9) {
        source.ended = true;
        const callback = source.onended;
        source.onended = null;
        callback?.();
      }
    }
  }
}

class RecordingPlayer extends SpeechPlayer {
  public pauseCalls = 0;
  public resumeCalls = 0;
  public stopCalls = 0;
  public readonly pauseTimes: number[] = [];
  public readonly stopTimes: number[] = [];

  public constructor(context: FakeAudioContext) {
    super({ audioContext: context });
  }

  public override pause(): void {
    this.pauseCalls += 1;
    this.pauseTimes.push(performance.now());
    super.pause();
  }

  public override async resume(): Promise<void> {
    this.resumeCalls += 1;
    await super.resume();
  }

  public override stop(options: { fadeMs?: number } = {}): SpeechPlayerSnapshot {
    this.stopCalls += 1;
    this.stopTimes.push(performance.now());
    return super.stop(options);
  }
}

interface DevicesHandle {
  devices: {
    getUserMedia(constraints: MediaStreamConstraints): Promise<MediaStream>;
    addEventListener(type: string, listener: () => void): void;
    removeEventListener(type: string, listener: () => void): void;
  };
  calls: MediaStreamConstraints[];
}

function fakeDevices(): DevicesHandle {
  const calls: MediaStreamConstraints[] = [];
  return {
    calls,
    devices: {
      async getUserMedia(constraints) {
        calls.push(constraints);
        return new FakeStream([new FakeTrack()]) as unknown as MediaStream;
      },
      addEventListener() {},
      removeEventListener() {},
    },
  };
}

function fakeVisibility() {
  let hidden = false;
  const listeners = new Set<(hidden: boolean) => void>();
  return {
    visibility: {
      get hidden() {
        return hidden;
      },
      subscribe(listener: (hidden: boolean) => void) {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
    },
    setHidden(next: boolean) {
      hidden = next;
      for (const listener of [...listeners]) listener(next);
    },
  };
}

class ScriptedTranscriber implements VoiceTranscriber {
  public readonly supportsStreaming: boolean;
  public readonly supportsEndOfTurn?: boolean;
  public readonly fullCalls: Float32Array[] = [];
  public readonly liveFrames: VoicePcmFrame[][] = [];
  public streamStarted = 0;
  public streamEnded = 0;
  public closeCalls = 0;
  public abortedStreams = 0;

  public constructor(
    private readonly options: {
      supportsStreaming?: boolean;
      supportsEndOfTurn?: boolean;
      updates?: (
        frame: VoicePcmFrame,
        index: number,
        received: VoicePcmFrame[],
      ) => VoiceTranscriptUpdate[];
      result?: (
        audio: Float32Array,
        call: number,
        options?: { onUpdate?: (update: VoiceTranscriptUpdate) => void },
      ) => Promise<VoiceTranscriptionResult> | VoiceTranscriptionResult;
    } = {},
  ) {
    this.supportsStreaming = options.supportsStreaming ?? true;
    if (options.supportsEndOfTurn !== undefined) {
      this.supportsEndOfTurn = options.supportsEndOfTurn;
    }
  }

  public async *transcribeStream(
    frames: AsyncIterable<VoicePcmFrame>,
    options?: { signal?: AbortSignal },
  ): AsyncIterable<VoiceTranscriptUpdate> {
    this.streamStarted += 1;
    const received: VoicePcmFrame[] = [];
    this.liveFrames.push(received);
    try {
      for await (const frame of frames) {
        if (options?.signal?.aborted === true) {
          this.abortedStreams += 1;
          return;
        }
        received.push(frame);
        const updates = this.options.updates?.(frame, received.length, received) ?? [];
        for (const update of updates) {
          if (options?.signal?.aborted === true) {
            this.abortedStreams += 1;
            return;
          }
          yield update;
        }
      }
    } finally {
      this.streamEnded += 1;
    }
  }

  public async transcribe(
    audio: Float32Array | { samples: Float32Array; sampleRate?: number },
    options?: { signal?: AbortSignal; onUpdate?: (update: VoiceTranscriptUpdate) => void },
  ): Promise<VoiceTranscriptionResult> {
    const samples = audio instanceof Float32Array ? audio : audio.samples;
    this.fullCalls.push(samples.slice());
    const call = this.fullCalls.length;
    if (options?.signal?.aborted === true) {
      throw new DOMException("aborted", "AbortError");
    }
    if (this.options.result !== undefined) {
      return await this.options.result(samples, call, options);
    }
    return { text: "user turn" };
  }

  public async close(): Promise<void> {
    this.closeCalls += 1;
  }
}

function scriptedSpeaker(options: {
  seconds?: number;
  sampleRate?: number;
  onSignal?: (signal: AbortSignal | undefined) => void;
  onClose?: () => void;
} = {}): SpeechSynthesizer & { requests: string[]; signal?: AbortSignal; closed: number } {
  const seconds = options.seconds ?? 1;
  const sampleRate = options.sampleRate ?? 1_000;
  const synth: SpeechSynthesizer & { requests: string[]; signal?: AbortSignal; closed: number } = {
    requests: [],
    closed: 0,
    languages: ["en"],
    voices: [{ id: "default", name: "Default", language: "en", license: "MIT" }],
    sampleRate,
    async *stream(text, streamOptions): AsyncGenerator<SpeechChunk> {
      synth.signal = streamOptions?.signal;
      options.onSignal?.(streamOptions?.signal);
      let index = 0;
      for await (const sentence of streamSpeechSentences(text, {
        ...(streamOptions?.signal === undefined ? {} : { signal: streamOptions.signal }),
      })) {
        synth.requests.push(sentence);
        yield {
          audio: new Float32Array(Math.round(seconds * sampleRate)).fill(0.2),
          sampleRate,
          text: sentence,
          textId: String(index++),
        };
      }
    },
    async close() {
      synth.closed += 1;
      options.onClose?.();
    },
  };
  return synth;
}

function frame(ms: number, value: number): Float32Array {
  return new Float32Array(Math.round(ms * 16)).fill(value);
}

function sleep(ms = 0): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function flush(): Promise<void> {
  await sleep(0);
}

async function until(predicate: () => boolean, timeoutMs = 1500): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!predicate()) {
    if (Date.now() > deadline) throw new Error("condition timed out");
    await sleep(5);
  }
}

interface ConversationHarnessOptions extends Partial<VoiceSessionOptions> {
  transcriberOptions?: ConstructorParameters<typeof ScriptedTranscriber>[0];
  speaker?: SpeechSynthesizer;
}

function harness(overrides: ConversationHarnessOptions = {}) {
  const transcriber = (overrides.transcriber ??
    new ScriptedTranscriber(overrides.transcriberOptions)) as ScriptedTranscriber & VoiceTranscriber;
  const devices = fakeDevices();
  const visibility = fakeVisibility();
  const context = new FakeAudioContext();
  const player = new RecordingPlayer(context);
  const speaker = overrides.speaker ?? scriptedSpeaker();
  const captures: FakeCapture[] = [];
  const session = createVoiceSession({
    mode: "conversation",
    transcriber,
    speaker,
    player,
    mediaDevices: devices.devices,
    createCapture: (stream, onFrame) => {
      const capture = new FakeCapture(stream, onFrame);
      captures.push(capture);
      return capture;
    },
    visibility: visibility.visibility,
    preRollMs: 100,
    speechStartMs: 20,
    bargeInConfirmMs: 40,
    silenceMs: 50,
    endOfTurnWaitMs: 50,
    maxTurnMs: 5_000,
    backchannelMaxMs: 500,
    minPressMs: 20,
    releaseTailMs: 10,
    ...overrides,
  });
  return { session, transcriber, devices, visibility, context, player, speaker, captures };
}

function stateEvents(session: ReturnType<typeof createVoiceSession>): string[] {
  const states: string[] = [];
  session.on("state-change", (event) => states.push(`${event.previous}->${event.state}`));
  return states;
}

describe("voice session conversation", () => {
  test("starts on speech with pre-roll and ends on silence without EOU", async () => {
    const { session, transcriber, captures } = harness({
      transcriberOptions: {
        supportsStreaming: false,
        supportsEndOfTurn: false,
        result: () => ({ text: "full conversation turn" }),
      },
      speechStartMs: 20,
      silenceMs: 50,
    });
    const states = stateEvents(session);
    const turns: string[] = [];
    const transcripts: Array<{ text: string; final: boolean }> = [];
    session.on("turn", (event) => turns.push(event.text));
    session.on("transcript", (event) => transcripts.push({ text: event.text, final: event.final }));
    await session.start();
    const capture = captures[0]!;
    capture.emit(frame(10, 0.1));
    capture.emit(frame(10, 0.2));
    expect(session.getState().state).toBe("user-speaking");
    capture.emit(frame(10, 0.3));
    for (let index = 0; index < 5; index++) capture.emit(frame(10, 0));
    await until(() => turns.length === 1);
    expect(turns).toEqual(["full conversation turn"]);
    expect(transcriber.fullCalls).toHaveLength(1);
    const audio = transcriber.fullCalls[0]!;
    expect(audio.length).toBeGreaterThanOrEqual(480);
    expect(audio[0]).toBeCloseTo(0.1, 5);
    expect(audio[160]).toBeCloseTo(0.2, 5);
    expect(audio[320]).toBeCloseTo(0.3, 5);
    expect(transcripts.some((entry) => entry.final && entry.text === "full conversation turn")).toBe(true);
    await until(() => session.getState().state === "listening");
    expect(states).toEqual([
      "idle->listening",
      "listening->user-speaking",
      "user-speaking->thinking",
      "thinking->listening",
    ]);
  });

  test("requires silence plus end-of-turn score when available", async () => {
    const { session, transcriber, captures } = harness({
      transcriberOptions: {
        supportsStreaming: true,
        supportsEndOfTurn: true,
        updates: (_frame, _index) => [
          _frame.samples[0] === 0
            ? { text: "", endOfTurn: true, endOfTurnProbability: 0.9 }
            : { text: "still talking", final: false },
        ],
        result: () => ({ text: "scored turn" }),
      },
      speechStartMs: 20,
      silenceMs: 50,
      endOfTurnWaitMs: 5_000,
    });
    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    const capture = captures[0]!;
    capture.emit(frame(10, 0.2));
    capture.emit(frame(10, 0.2));
    await flush();
    capture.emit(frame(10, 0));
    await flush();
    expect(session.getState().state).toBe("user-speaking");
    for (let index = 0; index < 3; index++) capture.emit(frame(10, 0));
    await flush();
    expect(turns).toEqual([]);
    expect(session.getState().state).toBe("user-speaking");
    capture.emit(frame(10, 0));
    await until(() => turns.length === 1);
    expect(turns).toEqual(["scored turn"]);
    expect(transcriber.fullCalls).toHaveLength(1);
  });

  test("falls back to silence after the configurable end-of-turn wait", async () => {
    const { session, captures } = harness({
      transcriberOptions: {
        supportsStreaming: true,
        supportsEndOfTurn: true,
        updates: () => [{ text: "no score", final: false }],
        result: () => ({ text: "fallback turn" }),
      },
      speechStartMs: 20,
      silenceMs: 50,
      endOfTurnWaitMs: 80,
    });
    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    const capture = captures[0]!;
    capture.emit(frame(10, 0.2));
    capture.emit(frame(10, 0.2));
    for (let index = 0; index < 5; index++) capture.emit(frame(10, 0));
    await flush();
    expect(turns).toEqual([]);
    expect(session.getState().state).toBe("user-speaking");
    for (let index = 0; index < 7; index++) capture.emit(frame(10, 0));
    await flush();
    expect(turns).toEqual([]);
    capture.emit(frame(10, 0));
    await until(() => turns.length === 1);
    expect(turns).toEqual(["fallback turn"]);
  });

  test("high end-of-turn score during the wait ends immediately", async () => {
    let seen = 0;
    const { session, captures } = harness({
      transcriberOptions: {
        supportsStreaming: true,
        supportsEndOfTurn: true,
        updates: (current) => {
          seen += 1;
          if (current.samples[0] === 0 && seen > 8) {
            return [{ text: "", endOfTurn: true, endOfTurnProbability: 0.95 }];
          }
          return [{ text: "talking", final: false }];
        },
        result: () => ({ text: "late score" }),
      },
      speechStartMs: 20,
      silenceMs: 50,
      endOfTurnWaitMs: 5_000,
    });
    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    const capture = captures[0]!;
    capture.emit(frame(10, 0.2));
    capture.emit(frame(10, 0.2));
    await flush();
    for (let index = 0; index < 5; index++) capture.emit(frame(10, 0));
    await flush();
    expect(turns).toEqual([]);
    capture.emit(frame(10, 0));
    await flush();
    capture.emit(frame(10, 0));
    await until(() => turns.length === 1);
    expect(turns).toEqual(["late score"]);
  });

  test("end-of-turn wait timer finishes a turn when no more frames arrive", async () => {
    const { session, captures } = harness({
      transcriberOptions: {
        supportsStreaming: true,
        supportsEndOfTurn: true,
        updates: () => [{ text: "waiting", final: false }],
        result: () => ({ text: "timer turn" }),
      },
      speechStartMs: 20,
      silenceMs: 20,
      endOfTurnWaitMs: 30,
    });
    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    const capture = captures[0]!;
    capture.emit(frame(10, 0.2));
    capture.emit(frame(10, 0.2));
    capture.emit(frame(10, 0));
    capture.emit(frame(10, 0));
    await until(() => turns.length === 1, 300);
    expect(turns).toEqual(["timer turn"]);
  });

  test("maxTurnMs ends a turn even while the user keeps talking", async () => {
    const { session, captures } = harness({
      transcriberOptions: {
        supportsStreaming: false,
        supportsEndOfTurn: false,
        result: () => ({ text: "max turn" }),
      },
      speechStartMs: 20,
      silenceMs: 500,
      maxTurnMs: 50,
    });
    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    const capture = captures[0]!;
    for (let index = 0; index < 12; index++) capture.emit(frame(10, 0.2));
    await until(() => turns.length === 1);
    expect(turns).toEqual(["max turn"]);
  });

  test("barge-in pauses immediately, cancels reply on confirmed speech, and reports heard/spoken text", async () => {
    const { session, transcriber, context, player, captures } = harness({
      speechStartMs: 10,
      bargeInConfirmMs: 40,
      silenceMs: 40,
      transcriberOptions: {
        supportsStreaming: true,
        supportsEndOfTurn: false,
        updates: (_frame, index) => [
          {
            text: index < 3 ? "hello there" : "what is the weather on mars",
            final: false,
          },
        ],
        result: (_audio, call) => ({
          text: call === 1 ? "hello there" : "what is the weather on mars",
        }),
      },
    });
    const states = stateEvents(session);
    const turns: string[] = [];
    const interrupted: VoiceSessionEventMap["interrupted"][] = [];
    let replyAborted = false;
    let signalSeen: AbortSignal | undefined;
    let speakResult: Awaited<ReturnType<typeof session.speak>> | null = null;
    let firstTurn = true;
    session.on("turn", ({ text, signal }) => {
      turns.push(text);
      if (!firstTurn) return;
      firstTurn = false;
      void (async () => {
        speakResult = await session.speak(
          (async function* () {
            yield "First sentence. Second sentence.";
            await new Promise<void>((resolve) => {
              signalSeen = signal;
              const mark = (): void => {
                replyAborted = true;
                resolve();
              };
              if (signal.aborted) mark();
              else signal.addEventListener("abort", mark, { once: true });
            });
          })(),
        );
      })();
    });
    session.on("interrupted", (event) => interrupted.push(event));
    await session.start();
    const capture = captures[0]!;
    capture.emit(frame(10, 0.2));
    capture.emit(frame(10, 0.2));
    await flush();
    for (let index = 0; index < 4; index++) capture.emit(frame(10, 0));
    await until(() => turns.length === 1);
    await flush();
    expect(session.getState().state).toBe("agent-speaking");
    expect(player.getState().state).toBe("playing");
    context.advance(1.05);
    expect(player.getState().heardText).toBe("First sentence.");

    const before = performance.now();
    capture.emit(frame(10, 0.3));
    const pauseLatencyMs = (player.pauseTimes.at(-1) ?? before) - before;
    expect(pauseLatencyMs).toBeGreaterThanOrEqual(0);
    expect(pauseLatencyMs).toBeLessThan(5);
    expect(player.pauseCalls).toBe(1);
    expect(player.stopCalls).toBe(0);
    expect(interrupted).toHaveLength(0);
    expect(replyAborted).toBe(false);
    expect(session.getState().state).toBe("user-speaking");
    await flush();
    await flush();

    capture.emit(frame(10, 0.3));
    await flush();
    expect(player.stopCalls).toBe(0);
    capture.emit(frame(10, 0.3));
    await flush();
    capture.emit(frame(10, 0.3));
    await until(() => interrupted.length === 1);
    expect(player.stopCalls).toBe(1);
    expect(interrupted[0]).toMatchObject({
      reason: "barge-in",
      heardText: "First sentence.",
    });
    expect(interrupted[0]!.spokenText).toContain("First sentence.");
    expect(interrupted[0]!.spokenText).toContain("Second sentence.");
    expect(replyAborted).toBe(true);
    expect(signalSeen?.aborted).toBe(true);
    await until(() => speakResult !== null);
    expect(speakResult).toMatchObject({
      interrupted: true,
      heardText: "First sentence.",
    });
    expect(transcriber.fullCalls).toHaveLength(1);
    for (let index = 0; index < 4; index++) capture.emit(frame(10, 0));
    await until(() => turns.length === 2);
    expect(turns).toEqual(["hello there", "what is the weather on mars"]);
    await until(() => session.getState().state === "listening");
    expect(states).toContain("agent-speaking->user-speaking");
    expect(states).toContain("user-speaking->thinking");
  });

  test("coughs, typing clicks, and background noise do not cancel the reply and resume playback", async () => {
    const { session, context, player, captures } = harness({
      speechStartMs: 20,
      bargeInConfirmMs: 40,
      silenceMs: 50,
      transcriberOptions: {
        supportsStreaming: true,
        supportsEndOfTurn: false,
        updates: () => [{ text: "ahem", final: false }],
        result: () => ({ text: "ahem" }),
      },
    });
    const turns: string[] = [];
    const interrupted: string[] = [];
    let speakResult: Awaited<ReturnType<typeof session.speak>> | null = null;
    session.on("turn", (event) => turns.push(event.text));
    session.on("interrupted", (event) => interrupted.push(event.reason));
    await session.start();
    const capture = captures[0]!;
    void (async () => {
      speakResult = await session.speak("First sentence. Second sentence.");
    })();
    await flush();
    expect(session.getState().state).toBe("agent-speaking");

    // Background noise below the speech threshold is ignored.
    for (let index = 0; index < 3; index++) capture.emit(frame(10, 0.005));
    expect(player.pauseCalls).toBe(0);
    expect(player.stopCalls).toBe(0);

    // A single typing click pauses briefly and resumes without ending the reply.
    capture.emit(frame(10, 0.5));
    expect(player.pauseCalls).toBe(1);
    await flush();
    capture.emit(frame(10, 0));
    capture.emit(frame(10, 0));
    await until(() => player.resumeCalls === 1);
    expect(session.getState().state).toBe("agent-speaking");
    expect(player.stopCalls).toBe(0);

    // A short cough has speech energy but is shorter than the barge-in confirm window.
    await flush();
    for (let index = 0; index < 3; index++) {
      capture.emit(frame(10, 0.4));
      await flush();
    }
    expect(session.getState().state).toBe("user-speaking");
    expect(player.stopCalls).toBe(0);
    for (let index = 0; index < 5; index++) {
      capture.emit(frame(10, 0));
      await flush();
    }
    await until(() => player.resumeCalls === 2);
    expect(player.stopCalls).toBe(0);
    expect(interrupted).toEqual([]);
    expect(turns).toEqual([]);
    expect(session.getState().state).toBe("agent-speaking");

    context.advance(2.1);
    await until(() => speakResult !== null);
    expect(speakResult).toMatchObject({
      interrupted: false,
      heardText: "First sentence. Second sentence.",
    });
    expect(interrupted).toEqual([]);
    await until(() => session.getState().state === "listening");
  });

  test("short replies such as mm-hm do not cancel playback or become turns", async () => {
    const { session, context, player, captures } = harness({
      speechStartMs: 20,
      bargeInConfirmMs: 40,
      silenceMs: 50,
      transcriberOptions: {
        supportsStreaming: true,
        supportsEndOfTurn: false,
        updates: (_frame, index) => [
          { text: index <= 1 ? "mm" : "mm-hm", final: false },
        ],
        result: () => ({ text: "mm-hm" }),
      },
    });
    const turns: string[] = [];
    const transcripts: string[] = [];
    const interrupted: string[] = [];
    const backchannels: VoiceSessionEventMap["backchannel"][] = [];
    let speakResult: Awaited<ReturnType<typeof session.speak>> | null = null;
    session.on("turn", (event) => turns.push(event.text));
    session.on("transcript", (event) => transcripts.push(event.text));
    session.on("interrupted", (event) => interrupted.push(event.reason));
    session.on("backchannel", (event) => backchannels.push(event));
    await session.start();
    const capture = captures[0]!;
    void (async () => {
      speakResult = await session.speak("Long reply. Second sentence.");
    })();
    await flush();
    capture.emit(frame(10, 0.2));
    await flush();
    capture.emit(frame(10, 0.2));
    await flush();
    expect(session.getState().state).toBe("user-speaking");
    expect(player.stopCalls).toBe(0);
    for (let index = 0; index < 5; index++) {
      capture.emit(frame(10, 0));
      await flush();
    }
    await until(() => backchannels.length === 1);
    expect(backchannels[0]).toEqual({ text: "mm-hm", overAgent: true });
    expect(player.stopCalls).toBe(0);
    expect(interrupted).toEqual([]);
    expect(turns).toEqual([]);
    expect(transcripts.some((text) => text.includes("mm"))).toBe(false);
    await until(() => player.resumeCalls === 1);
    expect(session.getState().state).toBe("agent-speaking");
    context.advance(2.1);
    await until(() => speakResult !== null);
    expect(speakResult).toMatchObject({ interrupted: false });
    expect(turns).toEqual([]);
  });

  test("backchannels while listening are reported separately and can be disabled", async () => {
    for (const enabled of [true, false]) {
      const { session, captures } = harness({
        speechStartMs: 20,
        silenceMs: 30,
        ...(enabled ? {} : { backchannels: false }),
        transcriberOptions: {
          supportsStreaming: true,
          supportsEndOfTurn: false,
          updates: () => [{ text: "mm-hm", final: false }],
          result: () => ({ text: "mm-hm" }),
        },
      });
      const turns: string[] = [];
      const backchannels: VoiceSessionEventMap["backchannel"][] = [];
      session.on("turn", (event) => turns.push(event.text));
      session.on("backchannel", (event) => backchannels.push(event));
      await session.start();
      const capture = captures[0]!;
      capture.emit(frame(10, 0.2));
      capture.emit(frame(10, 0.2));
      for (let index = 0; index < 3; index++) capture.emit(frame(10, 0));
      await until(() => (enabled ? backchannels.length === 1 : turns.length === 1));
      if (enabled) {
        expect(backchannels[0]).toEqual({ text: "mm-hm", overAgent: false });
        expect(turns).toEqual([]);
      } else {
        expect(turns).toEqual(["mm-hm"]);
        expect(backchannels).toEqual([]);
      }
      await session.close();
    }
  });

  test("ignores input closely matching recently spoken text but not genuine new speech", async () => {
    const echoHarness = harness({
      speechStartMs: 10,
      bargeInConfirmMs: 20,
      silenceMs: 30,
      transcriberOptions: {
        supportsStreaming: true,
        supportsEndOfTurn: false,
        updates: () => [{ text: "the quick brown fox jumps", final: false }],
        result: () => ({ text: "the quick brown fox jumps" }),
      },
    });
    const { session, context, player, captures } = echoHarness;
    const turns: string[] = [];
    const interrupted: string[] = [];
    let echoResult: Awaited<ReturnType<typeof session.speak>> | null = null;
    session.on("turn", (event) => turns.push(event.text));
    session.on("interrupted", (event) => interrupted.push(event.reason));
    await session.start();
    const capture = captures[0]!;
    void (async () => {
      echoResult = await session.speak("The quick brown fox jumps over the lazy dog.");
    })();
    await flush();
    capture.emit(frame(10, 0.2));
    await flush();
    expect(player.pauseCalls).toBe(1);
    expect(player.stopCalls).toBe(0);
    for (let index = 0; index < 3; index++) {
      capture.emit(frame(10, 0));
      await flush();
    }
    await until(() => player.resumeCalls >= 1);
    expect(player.stopCalls).toBe(0);
    expect(interrupted).toEqual([]);
    expect(turns).toEqual([]);
    await flush();
    expect(session.getState().state).toBe("agent-speaking");
    context.advance(1.1);
    await until(() => echoResult !== null);
    expect(echoResult).toMatchObject({
      interrupted: false,
      heardText: "The quick brown fox jumps over the lazy dog.",
    });
    await session.close();

    const genuineHarness = harness({
      speechStartMs: 10,
      bargeInConfirmMs: 20,
      silenceMs: 30,
      transcriberOptions: {
        supportsStreaming: true,
        supportsEndOfTurn: false,
        updates: () => [{ text: "what is the weather today", final: false }],
        result: () => ({ text: "what is the weather today" }),
      },
    });
    const genuine = genuineHarness;
    const genuineTurns: string[] = [];
    const genuineInterrupted: string[] = [];
    genuine.session.on("turn", (event) => genuineTurns.push(event.text));
    genuine.session.on("interrupted", (event) => genuineInterrupted.push(event.reason));
    await genuine.session.start();
    const genuineCapture = genuine.captures[0]!;
    void genuine.session.speak("The quick brown fox jumps over the lazy dog.");
    await flush();
    genuineCapture.emit(frame(10, 0.2));
    await flush();
    genuineCapture.emit(frame(10, 0.2));
    await flush();
    await until(() => genuineInterrupted.length === 1);
    expect(genuineInterrupted).toEqual(["barge-in"]);
    for (let index = 0; index < 3; index++) {
      genuineCapture.emit(frame(10, 0));
      await flush();
    }
    await until(() => genuineTurns.length === 1);
    expect(genuineTurns).toEqual(["what is the weather today"]);
    await genuine.session.close();

    const disabled = harness({
      speechStartMs: 10,
      bargeInConfirmMs: 20,
      silenceMs: 30,
      echoSuppression: false,
      transcriberOptions: {
        supportsStreaming: true,
        supportsEndOfTurn: false,
        updates: () => [{ text: "the quick brown fox jumps", final: false }],
        result: () => ({ text: "the quick brown fox jumps" }),
      },
    });
    const disabledInterrupted: string[] = [];
    disabled.session.on("interrupted", (event) => disabledInterrupted.push(event.reason));
    await disabled.session.start();
    void disabled.session.speak("The quick brown fox jumps over the lazy dog.");
    await flush();
    disabled.captures[0]!.emit(frame(10, 0.2));
    await flush();
    disabled.captures[0]!.emit(frame(10, 0.2));
    await flush();
    await until(() => disabledInterrupted.length === 1);
    expect(disabledInterrupted).toEqual(["barge-in"]);
    await disabled.session.close();
  });

  test("a partial echo prefix that later diverges still confirms genuine barge-in", async () => {
    const { session, context, player, captures } = harness({
      speechStartMs: 10,
      bargeInConfirmMs: 20,
      silenceMs: 30,
      transcriberOptions: {
        supportsStreaming: true,
        supportsEndOfTurn: false,
        updates: (_frame, index) => [
          {
            text:
              index <= 1
                ? "the weather today"
                : "the weather today in paris",
            final: false,
          },
        ],
        result: () => ({ text: "the weather today in paris" }),
      },
    });
    const turns: string[] = [];
    const interrupted: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    session.on("interrupted", (event) => interrupted.push(event.reason));
    await session.start();
    const capture = captures[0]!;
    void session.speak("The weather today is sunny.");
    await flush();
    capture.emit(frame(10, 0.2));
    await flush();
    expect(player.stopCalls).toBe(0);
    expect(interrupted).toEqual([]);
    capture.emit(frame(10, 0.2));
    await flush();
    await until(() => interrupted.length === 1);
    expect(interrupted).toEqual(["barge-in"]);
    expect(turns).toEqual([]);
    for (let index = 0; index < 3; index++) {
      capture.emit(frame(10, 0));
      await flush();
    }
    await until(() => turns.length === 1);
    expect(turns).toEqual(["the weather today in paris"]);
    await session.close();
  });

  test("conversation uses the local transcriber adapter with end-of-turn score", async () => {
    let framesSeen = 0;
    const local = {
      modelId: "fake-local",
      language: "en",
      async transcribe() {
        return { text: "local conversation turn", words: [], updates: [] };
      },
      async *transcribeStream(frames: AsyncIterable<VoicePcmFrame>) {
        for await (const current of frames) {
          framesSeen += 1;
          yield { text: "local partial", final: false, startMs: 0, endMs: 10 };
          if (current.samples[0] === 0) {
            yield {
              text: "",
              kind: "end_of_turn" as const,
              endOfTurn: true,
              endOfTurnProbability: 0.9,
              startMs: 0,
              endMs: 10,
            };
          }
        }
      },
      getAudio() {
        return undefined;
      },
      async close() {},
    };
    const { session, captures } = harness({
      transcriber: createLocalVoiceTranscriber(local) as unknown as ScriptedTranscriber,
      speechStartMs: 20,
      silenceMs: 50,
      endOfTurnWaitMs: 5_000,
    });
    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    const capture = captures[0]!;
    capture.emit(frame(10, 0.2));
    capture.emit(frame(10, 0.2));
    await flush();
    for (let index = 0; index < 5; index++) {
      capture.emit(frame(10, 0));
      await flush();
    }
    await until(() => turns.length === 1);
    expect(turns).toEqual(["local conversation turn"]);
    expect(framesSeen).toBeGreaterThan(0);
  });

  test("conversation works with the sap-server transcriber over uploads", async () => {
    const calls: string[] = [];
    const fakeClient = {
      async create() {
        calls.push("create");
        return { id: "rec-conv", status: "uploading", event_cursor: 0 };
      },
      createUploader() {
        return {
          async start() {
            calls.push("upload");
          },
          async finalize() {
            calls.push("finalize");
          },
          dispose() {},
        };
      },
      async get() {
        calls.push("get");
        return {
          id: "rec-conv",
          status: "ready",
          provisional: null,
          parts: [
            {
              status: "ready",
              transcript: {
                status: "final",
                utterances: [{ id: "u1", start_ms: 0, end_ms: 100, text: "server conversation turn" }],
              },
            },
          ],
        };
      },
      async delete() {
        calls.push("delete");
      },
    } as unknown as RecordingsClient;
    const transcriber = createServerVoiceTranscriber(fakeClient, { pollIntervalMs: 1 });
    const { session, captures } = harness({
      transcriber: transcriber as unknown as ScriptedTranscriber,
      speechStartMs: 20,
      silenceMs: 50,
      endOfTurnWaitMs: 5_000,
    });
    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    const capture = captures[0]!;
    capture.emit(frame(10, 0.2));
    capture.emit(frame(10, 0.2));
    for (let index = 0; index < 5; index++) capture.emit(frame(10, 0));
    await until(() => turns.length === 1);
    expect(turns).toEqual(["server conversation turn"]);
    expect(calls).toContain("create");
    expect(calls).toContain("upload");
    expect(calls).toContain("finalize");
    expect(calls.at(-1)).toBe("delete");
  });

  test("server transcriber barge-in ignores echo and confirms genuine speech", async () => {
    let upload = 0;
    const fakeClient = {
      async create() {
        upload += 1;
        return { id: `rec-barge-${upload}`, status: "uploading", event_cursor: 0 };
      },
      createUploader() {
        return {
          async start() {},
          async finalize() {},
          dispose() {},
        };
      },
      async get() {
        const text = upload === 1 ? "the quick brown fox jumps" : "tell me about mars";
        return {
          id: `rec-barge-${upload}`,
          status: "ready",
          provisional: null,
          parts: [
            {
              status: "ready",
              transcript: {
                status: "final",
                utterances: [{ id: "u1", start_ms: 0, end_ms: 100, text }],
              },
            },
          ],
        };
      },
      async delete() {},
    } as unknown as RecordingsClient;
    const transcriber = createServerVoiceTranscriber(fakeClient, { pollIntervalMs: 1 });
    const { session, context, player, captures } = harness({
      transcriber: transcriber as unknown as ScriptedTranscriber,
      speechStartMs: 10,
      bargeInConfirmMs: 20,
      silenceMs: 40,
    });
    const turns: string[] = [];
    const interrupted: string[] = [];
    let speakResult: Awaited<ReturnType<typeof session.speak>> | null = null;
    session.on("turn", (event) => turns.push(event.text));
    session.on("interrupted", (event) => interrupted.push(event.reason));
    await session.start();
    const capture = captures[0]!;
    void (async () => {
      speakResult = await session.speak("The quick brown fox jumps over the lazy dog.");
    })();
    await flush();
    capture.emit(frame(10, 0.2));
    for (let index = 0; index < 4; index++) capture.emit(frame(10, 0));
    await until(() => player.resumeCalls === 1);
    expect(player.stopCalls).toBe(0);
    expect(interrupted).toEqual([]);
    expect(turns).toEqual([]);
    await flush();

    capture.emit(frame(10, 0.2));
    capture.emit(frame(10, 0.2));
    for (let index = 0; index < 4; index++) capture.emit(frame(10, 0));
    await until(() => turns.length === 1);
    expect(turns).toEqual(["tell me about mars"]);
    expect(interrupted).toEqual(["barge-in"]);
    expect(player.stopCalls).toBe(1);
    await until(() => speakResult !== null);
    expect(speakResult).toMatchObject({ interrupted: true });
    await session.close();
    void context;
  });

  test("speaks with custom, local-registry, server, and browser synthesizers", async () => {
    const cases: Array<{
      name: string;
      create: () => Promise<{
        speaker: SpeechSynthesizer;
        context: FakeAudioContext;
        advance: (controller: FakeAudioContext) => void;
      }>;
      expected: string;
    }> = [
      {
        name: "custom",
        create: async () => {
          const context = new FakeAudioContext();
          return {
            speaker: scriptedSpeaker({ seconds: 0.2 }),
            context,
            advance: (ctx) => ctx.advance(0.5),
          };
        },
        expected: "Custom reply.",
      },
      {
        name: "local registry",
        create: async () => {
          const context = new FakeAudioContext();
          const registry = createSpeechRegistry([]);
          registry.registerSynthesizer(
            {
              id: "local-test",
              name: "Local test",
              languages: ["en"],
              voices: [{ id: "default", name: "Default", language: "en", license: "MIT" }],
              license: "MIT",
              default: true,
            },
            scriptedSpeaker({ seconds: 0.2 }),
          );
          const speaker = await registry.load({ model: "local-test" });
          return { speaker, context, advance: (ctx) => ctx.advance(0.5) };
        },
        expected: "Local registry reply.",
      },
      {
        name: "server",
        create: async () => {
          const context = new FakeAudioContext();
          const wav = encodeWavPcm(Float32Array.of(0.25, -0.25, 0.25), 16_000);
          new DataView(wav).setUint32(40, 0, true);
          const speaker = createServerSynthesizer({
            baseUrl: "https://sap.test",
            languages: ["en"],
            fetch: (async () =>
              new Response(wav, {
                status: 202,
                headers: { "content-type": "audio/wav", "x-tts-request-id": "tts-1" },
              })) as unknown as typeof fetch,
          });
          return {
            speaker,
            context,
            advance: (ctx) => ctx.advance(1),
          };
        },
        expected: "Server reply.",
      },
      {
        name: "browser",
        create: async () => {
          const context = new FakeAudioContext();
          class FakeUtterance implements BrowserUtteranceLike {
            public text: string;
            public lang = "";
            public voice: BrowserUtteranceLike["voice"] = null;
            public onstart: (() => void) | null = null;
            public onend: (() => void) | null = null;
            public onerror: ((event: { error?: string }) => void) | null = null;
            public constructor(text = "") {
              this.text = text;
            }
          }
          const speech: BrowserSpeechSynthesisLike = {
            getVoices: () => [
              { name: "Local", lang: "en-US", default: true, voiceURI: "local" },
            ],
            speak(utterance) {
              setTimeout(() => utterance.onend?.(), 0);
            },
            cancel() {},
          };
          const speaker = createBrowserSpeechSynthesizer({
            speechSynthesis: speech,
            SpeechSynthesisUtterance: FakeUtterance,
          });
          return {
            speaker,
            context,
            advance: () => undefined,
          };
        },
        expected: "Browser reply.",
      },
    ];

    for (const entry of cases) {
      const context = new FakeAudioContext();
      const created = await entry.create();
      const transcriber = new ScriptedTranscriber({
        supportsStreaming: false,
        supportsEndOfTurn: false,
        result: () => ({ text: "turn" }),
      });
      const player = new RecordingPlayer(context);
      const devices = fakeDevices();
      const captures: FakeCapture[] = [];
      const session = createVoiceSession({
        mode: "conversation",
        transcriber,
        speaker: created.speaker,
        player,
        mediaDevices: devices.devices,
        createCapture: (stream, onFrame) => {
          const capture = new FakeCapture(stream, onFrame);
          captures.push(capture);
          return capture;
        },
        visibility: fakeVisibility().visibility,
        speechStartMs: 20,
        silenceMs: 30,
        supportsStreaming: false,
      });
      let result: Awaited<ReturnType<typeof session.speak>> | null = null;
      session.on("turn", () => {
        void (async () => {
          result = await session.speak(entry.expected);
        })();
      });
      await session.start();
      const capture = captures[0]!;
      capture.emit(frame(10, 0.2));
      capture.emit(frame(10, 0.2));
      for (let index = 0; index < 3; index++) capture.emit(frame(10, 0));
      await sleep(15);
      created.advance(context);
      await until(() => result !== null);
      expect(result, entry.name).toMatchObject({
        interrupted: false,
        heardText: entry.expected,
      });
      expect(session.getState().heardText, entry.name).toBe(entry.expected);
      await session.close();
    }
  });

  test("speak cancellation propagates through external signals and turn signals", async () => {
    const { session, player, captures } = harness();
    await session.start();
    const controller = new AbortController();
    const interrupted: VoiceSessionEventMap["interrupted"][] = [];
    session.on("interrupted", (event) => interrupted.push(event));
    const speaking = session.speak("Long reply text.", { signal: controller.signal });
    await flush();
    controller.abort();
    const result = await speaking;
    expect(result).toMatchObject({ interrupted: true, heardText: "" });
    expect(interrupted).toHaveLength(1);
    expect(interrupted[0]).toMatchObject({ reason: "cancelled", heardText: "" });
    expect(player.stopCalls).toBe(1);
    expect(session.getState().state).toBe("listening");
    expect(captures[0]!.stopped).toBe(0);
    await session.close();
  });

  test("mode switching keeps the microphone stream, stops active speech, and preserves push-to-talk", async () => {
    const { session, devices, captures, player, transcriber } = harness({
      transcriberOptions: {
        supportsStreaming: false,
        supportsEndOfTurn: false,
        result: () => ({ text: "ptt after conversation" }),
      },
    });
    const interrupted: string[] = [];
    session.on("interrupted", (event) => interrupted.push(event.reason));
    await session.start();
    expect(devices.calls).toHaveLength(1);
    void session.speak("A long spoken reply.");
    await flush();
    expect(session.getState().state).toBe("agent-speaking");
    session.setMode("push-to-talk");
    expect(interrupted).toEqual(["mode-change"]);
    expect(player.stopCalls).toBe(1);
    expect(session.getState().state).toBe("listening");
    expect(devices.calls).toHaveLength(1);
    expect(captures).toHaveLength(1);

    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    session.pressPushToTalk();
    await sleep(25);
    captures[0]!.emit(frame(10, 0.2));
    session.releasePushToTalk();
    await until(() => turns.length === 1);
    expect(turns).toEqual(["ptt after conversation"]);
    expect(transcriber.fullCalls).toHaveLength(1);
    expect(devices.calls).toHaveLength(1);
    expect(captures).toHaveLength(1);
    await session.close();
    expect(captures[0]!.stream.getAudioTracks()[0]!.stopCalls).toBe(1);
  });

  test("synthesis failures and speak() precondition errors report speech-failed", async () => {
    const noSpeaker = createVoiceSession({
      mode: "conversation",
      transcriber: new ScriptedTranscriber({ supportsStreaming: false }),
      player: new RecordingPlayer(new FakeAudioContext()),
      mediaDevices: fakeDevices().devices,
      createCapture: (stream, onFrame) => new FakeCapture(stream, onFrame),
      visibility: fakeVisibility().visibility,
    });
    await noSpeaker.start();
    await expect(noSpeaker.speak("hello")).rejects.toMatchObject({ code: "speech-failed" });
    await noSpeaker.close();

    const failingSpeaker: SpeechSynthesizer = {
      languages: ["en"],
      voices: [],
      sampleRate: 1_000,
      async *stream() {
        throw new Error("synthesis exploded");
      },
      async close() {},
    };
    const failing = harness({ speaker: failingSpeaker });
    const errors: string[] = [];
    failing.session.on("error", (error) => errors.push(error.code));
    await failing.session.start();
    await expect(failing.session.speak("boom")).rejects.toMatchObject({
      code: "speech-failed",
    });
    expect(failing.session.getState().state).toBe("error");
    expect(errors).toEqual(["speech-failed"]);
    await failing.session.close();
  });

  test("speaking while muted rejects, and mute interrupts active speech", async () => {
    const { session, transcriber, captures } = harness();
    const interrupted: string[] = [];
    session.on("interrupted", (event) => interrupted.push(event.reason));
    await session.start();
    const speaking = session.speak("A long reply.");
    await flush();
    await session.mute();
    expect(interrupted).toContain("muted");
    expect(session.getState().state).toBe("muted");
    await expect(session.speak("while muted")).rejects.toMatchObject({
      code: "speech-failed",
    });
    await expect(speaking).resolves.toMatchObject({ interrupted: true });
    expect(captures[0]!.stream.getAudioTracks()[0]!.stopCalls).toBe(1);
    expect(transcriber.fullCalls).toHaveLength(0);
    await session.close();
  });

  test("cancel and new turns abort stale turn reply signals", async () => {
    const { session, captures } = harness({
      speechStartMs: 20,
      silenceMs: 30,
      transcriberOptions: {
        supportsStreaming: false,
        supportsEndOfTurn: false,
        result: () => ({ text: "turn" }),
      },
    });
    const signals: AbortSignal[] = [];
    session.on("turn", ({ signal }) => signals.push(signal));
    await session.start();
    const capture = captures[0]!;
    const emitTurn = async () => {
      capture.emit(frame(10, 0.2));
      capture.emit(frame(10, 0.2));
      for (let index = 0; index < 3; index++) capture.emit(frame(10, 0));
    };
    await emitTurn();
    await until(() => signals.length === 1);
    await until(() => session.getState().state === "listening");
    expect(signals[0]!.aborted).toBe(false);
    session.cancel();
    expect(signals[0]!.aborted).toBe(true);

    await emitTurn();
    await until(() => signals.length === 2);
    await until(() => session.getState().state === "listening");
    expect(signals[1]!.aborted).toBe(false);
    await emitTurn();
    // Emitting the new turn aborts the previous turn's stale reply signal.
    await until(() => signals[1]!.aborted === true);
    await until(() => signals.length === 3);
    await session.close();
  });

  test("consecutive identical turns each emit a final transcript and reset transcript state", async () => {
    const { session, captures } = harness({
      speechStartMs: 20,
      silenceMs: 30,
      transcriberOptions: {
        supportsStreaming: false,
        supportsEndOfTurn: false,
        result: () => ({ text: "yes" }),
      },
    });
    const finals: string[] = [];
    session.on("transcript", (event) => {
      if (event.final) finals.push(event.text);
    });
    await session.start();
    const capture = captures[0]!;
    for (let turn = 0; turn < 2; turn++) {
      capture.emit(frame(10, 0.2));
      capture.emit(frame(10, 0.2));
      for (let index = 0; index < 3; index++) capture.emit(frame(10, 0));
      await until(() => finals.length === turn + 1);
      await until(() => session.getState().state === "listening");
      expect(session.getState().transcript).toBe("yes");
    }
    expect(finals).toEqual(["yes", "yes"]);
  });

  test("browser speechSynthesis speaker pauses, resumes, and cancels during barge-in", async () => {
    function browserSpeechHarness() {
      const context = new FakeAudioContext();
      const player = new RecordingPlayer(context);
      let utterance: BrowserUtteranceLike | null = null;
      let pauses = 0;
      let resumes = 0;
      let cancels = 0;
      const speech: BrowserSpeechSynthesisLike = {
        getVoices: () => [{ name: "Local", lang: "en-US", default: true, voiceURI: "local" }],
        speak(next) {
          utterance = next;
        },
        cancel() {
          cancels += 1;
        },
        pause() {
          pauses += 1;
        },
        resume() {
          resumes += 1;
        },
      };
      class FakeUtterance implements BrowserUtteranceLike {
        public text: string;
        public lang = "";
        public voice: BrowserUtteranceLike["voice"] = null;
        public onstart: (() => void) | null = null;
        public onend: (() => void) | null = null;
        public onerror: ((event: { error?: string }) => void) | null = null;
        public constructor(text = "") {
          this.text = text;
        }
      }
      const speaker = createBrowserSpeechSynthesizer({
        speechSynthesis: speech,
        SpeechSynthesisUtterance: FakeUtterance,
      });
      const transcriber = new ScriptedTranscriber({
        supportsStreaming: true,
        supportsEndOfTurn: false,
        updates: () => [{ text: "tell me a joke", final: false }],
        result: () => ({ text: "tell me a joke" }),
      });
      const devices = fakeDevices();
      const captures: FakeCapture[] = [];
      const session = createVoiceSession({
        mode: "conversation",
        transcriber,
        speaker,
        player,
        mediaDevices: devices.devices,
        createCapture: (stream, onFrame) => {
          const capture = new FakeCapture(stream, onFrame);
          captures.push(capture);
          return capture;
        },
        visibility: fakeVisibility().visibility,
        speechStartMs: 10,
        bargeInConfirmMs: 20,
        silenceMs: 30,
      });
      return {
        session,
        player,
        speech,
        captures,
        get utterance() {
          return utterance;
        },
        counters: () => ({ pauses, resumes, cancels }),
      };
    }

    const falseAlarm = browserSpeechHarness();
    let falseResult: Awaited<ReturnType<typeof falseAlarm.session.speak>> | null = null;
    const falseInterrupted: string[] = [];
    falseAlarm.session.on("interrupted", (event) => falseInterrupted.push(event.reason));
    await falseAlarm.session.start();
    void (async () => {
      falseResult = await falseAlarm.session.speak("First sentence. Second sentence.");
    })();
    await flush();
    expect(falseAlarm.session.getState().spokenText).toBe("First sentence.");
    const falseCapture = falseAlarm.captures[0]!;
    falseCapture.emit(frame(10, 0.2));
    await flush();
    falseCapture.emit(frame(10, 0));
    falseCapture.emit(frame(10, 0));
    falseCapture.emit(frame(10, 0));
    await until(() => falseAlarm.counters().pauses === 1);
    await until(() => falseAlarm.counters().resumes === 1);
    expect(falseInterrupted).toEqual([]);
    expect(falseAlarm.player.stopCalls).toBe(0);
    // Finish both browser utterances so normal playback resolves.
    falseAlarm.utterance!.onend?.();
    await flush();
    await until(() => falseAlarm.utterance !== null);
    falseAlarm.utterance!.onend?.();
    await until(() => falseResult !== null);
    expect(falseResult).toMatchObject({
      interrupted: false,
      heardText: "First sentence. Second sentence.",
    });
    await falseAlarm.session.close();

    const genuine = browserSpeechHarness();
    let genuineResult: Awaited<ReturnType<typeof genuine.session.speak>> | null = null;
    const interrupted: VoiceSessionEventMap["interrupted"][] = [];
    genuine.session.on("interrupted", (event) => interrupted.push(event));
    await genuine.session.start();
    void (async () => {
      genuineResult = await genuine.session.speak("First sentence. Second sentence.");
    })();
    await flush();
    genuine.captures[0]!.emit(frame(10, 0.2));
    await flush();
    genuine.captures[0]!.emit(frame(10, 0.2));
    await flush();
    await until(() => interrupted.length === 1);
    expect(interrupted[0]).toMatchObject({
      reason: "barge-in",
      heardText: "",
    });
    expect(interrupted[0]!.spokenText).toBe("First sentence.");
    expect(genuine.counters().cancels).toBeGreaterThanOrEqual(1);
    expect(genuine.counters().resumes).toBeGreaterThanOrEqual(1);
    await until(() => genuineResult !== null);
    expect(genuineResult).toMatchObject({ interrupted: true });
    await genuine.session.cancel();
    const nextSpeak = genuine.session.speak("Third sentence.");
    await flush();
    expect(genuine.session.getState().spokenText).toBe("Third sentence.");
    expect(genuine.utterance?.text).toBe("Third sentence.");
    genuine.utterance!.onend?.();
    const nextResult = await nextSpeak;
    expect(nextResult).toMatchObject({
      interrupted: false,
      heardText: "Third sentence.",
    });
    await genuine.session.close();
  });

  test("recover during agent playback stops speech instead of leaving audio over listening", async () => {
    const { session, player } = harness();
    const interrupted: VoiceSessionEventMap["interrupted"][] = [];
    session.on("interrupted", (event) => interrupted.push(event));
    await session.start();
    void session.speak("A long reply.");
    await flush();
    expect(session.getState().state).toBe("agent-speaking");
    await session.recover();
    expect(interrupted).toHaveLength(1);
    expect(interrupted[0]!.reason).toBe("cancelled");
    expect(player.stopCalls).toBe(1);
    expect(session.getState().state).toBe("listening");
    await session.close();
  });

  test("a discarded backchannel does not abort the previous turn reply signal or wipe transcript", async () => {
    let call = 0;
    const { session, captures } = harness({
      speechStartMs: 20,
      silenceMs: 30,
      transcriberOptions: {
        supportsStreaming: false,
        supportsEndOfTurn: false,
        result: () => {
          call += 1;
          return { text: call === 1 ? "first reply" : "mm-hm" };
        },
      },
    });
    const signals: AbortSignal[] = [];
    const backchannels: VoiceSessionEventMap["backchannel"][] = [];
    session.on("turn", ({ signal }) => signals.push(signal));
    session.on("backchannel", (event) => backchannels.push(event));
    await session.start();
    const capture = captures[0]!;
    capture.emit(frame(10, 0.2));
    capture.emit(frame(10, 0.2));
    for (let index = 0; index < 3; index++) capture.emit(frame(10, 0));
    await until(() => signals.length === 1);
    await until(() => session.getState().state === "listening");
    expect(session.getState().transcript).toBe("first reply");
    expect(signals[0]!.aborted).toBe(false);

    capture.emit(frame(10, 0.2));
    capture.emit(frame(10, 0.2));
    for (let index = 0; index < 3; index++) capture.emit(frame(10, 0));
    await until(() => backchannels.length === 1);
    expect(backchannels[0]).toEqual({ text: "mm-hm", overAgent: false });
    expect(signals[0]!.aborted).toBe(false);
    expect(session.getState().transcript).toBe("first reply");
    await session.close();
  });

  test("a rejected push-to-talk tap does not abort the previous turn reply signal", async () => {
    const transcriber = new ScriptedTranscriber({
      supportsStreaming: false,
      supportsEndOfTurn: false,
      result: () => ({ text: "ptt turn" }),
    });
    const devices = fakeDevices();
    const captures: FakeCapture[] = [];
    const session = createVoiceSession({
      mode: "push-to-talk",
      transcriber,
      mediaDevices: devices.devices,
      createCapture: (stream, onFrame) => {
        const capture = new FakeCapture(stream, onFrame);
        captures.push(capture);
        return capture;
      },
      visibility: fakeVisibility().visibility,
      minPressMs: 100,
      releaseTailMs: 10,
    });
    const signals: AbortSignal[] = [];
    session.on("turn", ({ signal }) => signals.push(signal));
    await session.start();
    const capture = captures[0]!;
    session.pressPushToTalk();
    await sleep(120);
    capture.emit(frame(10, 0.2));
    session.releasePushToTalk();
    await until(() => signals.length === 1);
    expect(signals[0]!.aborted).toBe(false);
    session.pressPushToTalk();
    session.releasePushToTalk();
    await sleep(20);
    expect(signals[0]!.aborted).toBe(false);
    expect(session.getState().state).toBe("listening");
    await session.close();
  });

  test("closing during conversation cancels turns, speech, timers, and adapters", async () => {
    let speakerClosed = 0;
    const { session, player, captures, visibility, transcriber } = harness({
      speaker: scriptedSpeaker({ onClose: () => (speakerClosed += 1) }),
    });
    const interrupted: string[] = [];
    session.on("interrupted", (event) => interrupted.push(event.reason));
    await session.start();
    void session.speak(
      (async function* () {
        yield "Long reply.";
        await new Promise<void>(() => {});
      })(),
    );
    await flush();
    expect(session.getState().state).toBe("agent-speaking");
    await session.close();
    expect(interrupted).toContain("closed");
    expect(player.stopCalls).toBeGreaterThanOrEqual(1);
    expect(speakerClosed).toBe(1);
    expect(transcriber.closeCalls).toBe(1);
    expect(captures[0]!.stopped).toBe(1);
    expect(captures[0]!.stream.getAudioTracks()[0]!.stopCalls).toBe(1);
    expect(visibility.visibility.hidden).toBe(false);
    expect(session.getState().state).toBe("idle");
    await expect(session.start()).rejects.toMatchObject({ code: "closed" });
  });
});
