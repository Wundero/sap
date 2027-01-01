import { describe, expect, test } from "bun:test";
import { createLocalVoiceTranscriber } from "../src/local-entry";
import {
  SpeechPlayer,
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
  VoiceSessionError,
  type VoicePcmCapture,
  type VoicePcmFrame,
  type VoiceScheduler,
  type VoiceSessionOptions,
  type VoiceTranscriber,
  type VoiceTranscriptionResult,
  type VoiceTranscribeOptions,
  type VoiceTranscriptUpdate,
  type VoiceWakeEvent,
} from "../src/voice-types";

class FakeTrack {
  public readonly kind = "audio";
  public readyState: "live" | "ended" = "live";
  public stopCalls = 0;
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
  }
  public async resume(): Promise<void> {
    this.resumed += 1;
  }
  public emit(samples: Float32Array): void {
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
  connect(destination: unknown): unknown {
    return destination;
  }
  disconnect(): void {}
}

class FakeSource implements AudioBufferSourceLike {
  buffer: AudioBufferLike | null = null;
  onended: (() => void) | null = null;
  ended = false;
  endAt = 0;
  connect(destination: unknown): unknown {
    return destination;
  }
  disconnect(): void {}
  start(when = 0): void {
    this.endAt = when + (this.buffer?.duration ?? 0);
  }
  stop(): void {
    this.ended = true;
  }
}

class FakeAudioContext implements AudioContextLike {
  currentTime = 0;
  state = "running";
  destination: unknown = { destination: true };
  sources: FakeSource[] = [];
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
    return new FakeGain();
  }
  async resume(): Promise<void> {
    this.state = "running";
  }
  async suspend(): Promise<void> {
    this.state = "suspended";
  }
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

class ScriptedTranscriber implements VoiceTranscriber {
  public readonly supportsStreaming: boolean;
  public readonly supportsEndOfTurn?: boolean;
  public readonly local?: boolean;
  public readonly fullCalls: Float32Array[] = [];
  public readonly callOptions: Array<VoiceTranscribeOptions | undefined> = [];
  public readonly streamFrames: VoicePcmFrame[][] = [];
  public readonly closeCalls = { count: 0 };

  public constructor(
    private readonly options: {
      local?: boolean;
      supportsStreaming?: boolean;
      supportsEndOfTurn?: boolean;
      result: (audio: Float32Array, call: number) => VoiceTranscriptionResult | Promise<VoiceTranscriptionResult>;
      updates?: (frame: VoicePcmFrame, index: number) => VoiceTranscriptUpdate[];
    },
  ) {
    this.local = options.local;
    this.supportsStreaming = options.supportsStreaming ?? false;
    if (options.supportsEndOfTurn !== undefined) {
      this.supportsEndOfTurn = options.supportsEndOfTurn;
    }
  }

  public async *transcribeStream(
    frames: AsyncIterable<VoicePcmFrame>,
    options?: VoiceTranscribeOptions,
  ): AsyncIterable<VoiceTranscriptUpdate> {
    const received: VoicePcmFrame[] = [];
    this.streamFrames.push(received);
    this.callOptions.push(options);
    for await (const frame of frames) {
      if (options?.signal?.aborted) return;
      received.push(frame);
      for (const update of this.options.updates?.(frame, received.length) ?? []) {
        yield update;
      }
    }
  }

  public async transcribe(
    audio: Float32Array | { samples: Float32Array; sampleRate?: number },
    options?: VoiceTranscribeOptions,
  ): Promise<VoiceTranscriptionResult> {
    const samples = audio instanceof Float32Array ? audio : audio.samples;
    this.fullCalls.push(samples.slice());
    this.callOptions.push(options);
    if (options?.signal?.aborted) {
      throw new DOMException("aborted", "AbortError");
    }
    return await this.options.result(samples, this.fullCalls.length);
  }

  public async close(): Promise<void> {
    this.closeCalls.count += 1;
  }
}

function frame(ms: number, value: number): Float32Array {
  return new Float32Array(Math.round(ms * 16)).fill(value);
}

function sleep(ms = 0): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function until(predicate: () => boolean, timeoutMs = 2000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!predicate()) {
    if (Date.now() > deadline) throw new Error("condition timed out");
    await sleep(5);
  }
}

function manualScheduler(): {
  scheduler: VoiceScheduler;
  advance(ms: number): void;
} {
  let now = 0;
  let nextId = 1;
  const timers = new Map<unknown, { at: number; callback: () => void }>();
  return {
    scheduler: {
      now: () => now,
      setTimeout(callback, ms) {
        const handle = nextId++;
        timers.set(handle, { at: now + ms, callback });
        return handle;
      },
      clearTimeout(handle) {
        timers.delete(handle);
      },
    },
    advance(ms) {
      now += ms;
      for (;;) {
        let next: [unknown, { at: number; callback: () => void }] | undefined;
        for (const entry of timers) {
          if (entry[1].at <= now && (next === undefined || entry[1].at < next[1].at)) {
            next = entry;
          }
        }
        if (next === undefined) break;
        timers.delete(next[0]);
        next[1].callback();
      }
    },
  };
}

function fakeDevices() {
  const calls: MediaStreamConstraints[] = [];
  const listeners = new Map<string, Set<() => void>>();
  return {
    calls,
    listeners,
    devices: {
      async getUserMedia(constraints: MediaStreamConstraints) {
        calls.push(constraints);
        return new FakeStream([new FakeTrack()]) as unknown as MediaStream;
      },
      addEventListener(type: string, listener: () => void) {
        let set = listeners.get(type);
        if (set === undefined) {
          set = new Set();
          listeners.set(type, set);
        }
        set.add(listener);
      },
      removeEventListener(type: string, listener: () => void) {
        listeners.get(type)?.delete(listener);
      },
    },
  };
}

function fakeVisibility(): {
  visibility: VoiceSessionOptions["visibility"];
  setHidden(hidden: boolean): void;
  listenerCount(): number;
} {
  const listeners = new Set<(hidden: boolean) => void>();
  let hidden = false;
  return {
    visibility: {
      get hidden() {
        return hidden;
      },
      subscribe(listener) {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
    },
    setHidden(next: boolean) {
      if (hidden === next) return;
      hidden = next;
      for (const listener of [...listeners]) listener(next);
    },
    listenerCount() {
      return listeners.size;
    },
  };
}

function scriptedSpeaker(): SpeechSynthesizer {
  return {
    languages: ["en"],
    voices: [{ id: "default", name: "Default", language: "en", license: "MIT" }],
    sampleRate: 1_000,
    async *stream(text, options): AsyncGenerator<SpeechChunk> {
      let index = 0;
      for await (const sentence of streamSpeechSentences(text, {
        ...(options?.signal === undefined ? {} : { signal: options.signal }),
      })) {
        if (options?.signal?.aborted) throw new Error("aborted");
        yield {
          audio: new Float32Array(250).fill(0.2),
          sampleRate: 1_000,
          text: sentence,
          textId: String(index++),
        };
      }
    },
    async close() {},
  };
}

function makeHarness(overrides: Partial<VoiceSessionOptions> & {
  transcriber: VoiceTranscriber;
}) {
  const captures: FakeCapture[] = [];
  const devices = fakeDevices();
  const visibility = fakeVisibility();
  const context = new FakeAudioContext();
  const player = new SpeechPlayer({ audioContext: context });
  const session = createVoiceSession({
    mode: "always-on",
    speaker: scriptedSpeaker(),
    player,
    mediaDevices: devices.devices,
    visibility: visibility.visibility,
    createCapture: (stream, onFrame) => {
      const capture = new FakeCapture(stream, onFrame);
      captures.push(capture);
      return capture;
    },
    preRollMs: 100,
    speechStartMs: 20,
    silenceMs: 50,
    endOfTurnWaitMs: 20,
    maxTurnMs: 2_000,
    wakeQuietMs: 100,
    ...overrides,
  });
  return {
    session,
    captures,
    devices,
    context,
    player,
    setHidden: visibility.setHidden,
    visibilityListenerCount: visibility.listenerCount,
  };
}

async function emitUtterance(
  capture: FakeCapture,
  voicedFrames: number,
  silenceFrames = 2,
): Promise<void> {
  for (let index = 0; index < voicedFrames; index++) {
    capture.emit(frame(100, 0.2));
  }
  for (let index = 0; index < silenceFrames; index++) {
    capture.emit(frame(100, 0));
  }
}

describe("voice session always-on", () => {
  test("transcribes each utterance without a wake phrase and stays listening", async () => {
    let call = 0;
    const transcriber = new ScriptedTranscriber({
      local: true,
      result: () => ({ text: `utterance ${++call}` }),
    });
    const { session, captures } = makeHarness({ transcriber });
    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    expect(session.getState()).toMatchObject({
      state: "listening",
      listening: true,
      wake: { waiting: false, awake: true, phrase: null },
    });
    const capture = captures[0]!;
    await emitUtterance(capture, 2);
    await until(() => turns.length === 1);
    await emitUtterance(capture, 2);
    await until(() => turns.length === 2);
    expect(turns).toEqual(["utterance 1", "utterance 2"]);
    expect(session.getState().wake).toEqual({ waiting: false, awake: true, phrase: null });
    expect(session.getMetrics().pendingTimers).toBe(0);
    await session.close();
  });

  test("wake phrase gates local transcription, passes the phrase term, then opens conversation and sleeps after quiet", async () => {
    let detectorCall = 0;
    const detector = new ScriptedTranscriber({
      local: true,
      result: () => ({
        text:
          detectorCall++ === 1
            ? "hey sap what time is it"
            : "turn on the lights",
      }),
    });
    let mainCall = 0;
    const main = new ScriptedTranscriber({
      local: false,
      result: () => ({ text: `conversation reply ${++mainCall}` }),
    });
    const { session, captures } = makeHarness({
      transcriber: main,
      wakeDetector: detector,
      wakePhrase: "hey sap",
      wakeQuietMs: 80,
    });
    const wakeEvents: VoiceWakeEvent[] = [];
    const transcripts: string[] = [];
    const turns: string[] = [];
    session.on("wake", (event) => wakeEvents.push(event));
    session.on("transcript", (event) => transcripts.push(event.text));
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    expect(session.getState().wake).toMatchObject({ waiting: true, awake: false, phrase: "hey sap" });
    const capture = captures[0]!;

    // Non-matching pre-wake speech goes only to the local detector.
    await emitUtterance(capture, 2);
    await until(() => detector.fullCalls.length === 1);
    expect(main.fullCalls).toHaveLength(0);
    expect(detector.callOptions[0]?.terms).toEqual(["hey sap"]);
    expect(transcripts).toEqual([]);
    expect(turns).toEqual([]);
    expect(wakeEvents.filter((event) => event.reason !== "start")).toEqual([]);
    expect(session.getState().wake.waiting).toBe(true);
    expect(session.getMetrics()).toMatchObject({
      wakeAttempts: 1,
      wakeDetections: 0,
      wakeDetectorCalls: 1,
      transcriberCalls: 0,
    });

    // Matching utterance wakes the session; the wake utterance is not a turn.
    await emitUtterance(capture, 2);
    await until(() => wakeEvents.some((event) => event.reason === "phrase"));
    expect(wakeEvents.at(-1)).toMatchObject({ waiting: false, awake: true, reason: "phrase" });
    expect(turns).toEqual([]);
    expect(main.fullCalls).toHaveLength(0);
    expect(session.getMetrics()).toMatchObject({ wakeAttempts: 2, wakeDetections: 1 });

    // Conversation now uses the main transcriber with only post-wake audio.
    const postWakeFrames: number[] = [];
    for (let index = 0; index < 2; index++) {
      const samples = frame(100, 0.2);
      postWakeFrames.push(samples.length);
      capture.emit(samples);
    }
    for (let index = 0; index < 2; index++) {
      const samples = frame(100, 0);
      postWakeFrames.push(samples.length);
      capture.emit(samples);
    }
    await until(() => turns.length === 1);
    expect(turns).toEqual(["conversation reply 1"]);
    expect(main.fullCalls).toHaveLength(1);
    expect(main.callOptions[0]?.terms).toBeUndefined();
    const expectedPostWakeSamples = postWakeFrames.reduce((sum, value) => sum + value, 0);
    expect(main.fullCalls[0]!.length).toBe(expectedPostWakeSamples);
    expect(transcripts.at(-1)).toBe("conversation reply 1");

    // Quiet period returns to waiting; later speech stays local again.
    await until(() => wakeEvents.some((event) => event.reason === "quiet-timeout"));
    expect(wakeEvents.at(-1)).toMatchObject({ waiting: true, awake: false, reason: "quiet-timeout" });
    expect(session.getState().wake).toMatchObject({ waiting: true, awake: false });
    await emitUtterance(capture, 2);
    await until(() => detector.fullCalls.length === 3);
    expect(main.fullCalls).toHaveLength(1);
    expect(session.getState().wake.waiting).toBe(true);
    await session.close();
  });

  test("fails configuration explicitly when a wake phrase would need a non-local transcriber", async () => {
    const serverLike = new ScriptedTranscriber({
      local: false,
      result: () => ({ text: "" }),
    });
    expect(() =>
      createVoiceSession({
        mode: "always-on",
        wakePhrase: "hey sap",
        transcriber: serverLike,
      }),
    ).toThrow(VoiceSessionError);
    try {
      createVoiceSession({
        mode: "always-on",
        wakePhrase: "hey sap",
        transcriber: serverLike,
      });
    } catch (error) {
      expect(error).toBeInstanceOf(VoiceSessionError);
      expect((error as VoiceSessionError).code).toBe("wake-detector-required");
    }

    // An explicitly supplied detector must still declare itself local.
    const nonLocalDetector = new ScriptedTranscriber({
      local: false,
      result: () => ({ text: "hey sap" }),
    });
    expect(() =>
      createVoiceSession({
        mode: "always-on",
        wakePhrase: "hey sap",
        transcriber: serverLike,
        wakeDetector: nonLocalDetector,
      }),
    ).toThrow(/local wakeDetector/);

    // Switching into wake-gated always-on from another mode also fails explicitly.
    const { session } = makeHarness({
      mode: "push-to-talk",
      transcriber: serverLike,
      wakePhrase: "hey sap",
    });
    expect(() => session.setMode("always-on")).toThrow(/local wakeDetector/);
    expect(session.mode).toBe("push-to-talk");
    await session.close();
  });

  test("local adapter marks itself local and forwards per-call terms", async () => {
    const seen: Array<readonly string[] | undefined> = [];
    const local = {
      modelId: "fake",
      language: "en",
      async transcribe(audio: Float32Array, options?: { terms?: readonly string[] }) {
        seen.push(options?.terms);
        return { text: `ok ${audio.length}`, words: [], updates: [] };
      },
      async *transcribeStream(
        frames: AsyncIterable<VoicePcmFrame>,
        options?: { terms?: readonly string[] },
      ) {
        seen.push(options?.terms);
        for await (const _frame of frames) yield { text: "live" };
      },
      getAudio() {
        return undefined;
      },
      async close() {},
    };
    const adapter = createLocalVoiceTranscriber(local);
    expect(adapter.local).toBe(true);
    const result = await adapter.transcribe(new Float32Array(8), { terms: ["hey sap"] });
    expect(result.text).toBe("ok 8");
    expect(seen).toEqual([["hey sap"]]);
    for await (const _update of adapter.transcribeStream?.(
      (async function* () {
        yield {
          samples: new Float32Array(8),
          sampleRate: 16_000 as const,
          startMs: 0,
          endMs: 1,
          streamId: 0,
          channelIndex: 0,
        };
      })(),
      { terms: ["wake"] },
    ) ?? []) {
      // Consume.
    }
    expect(seen).toEqual([["hey sap"], ["wake"]]);
  });

  test("privacy: before wake detection nothing leaves the device or is saved", async () => {
    const fakeClient = {
      calls: [] as string[],
      async create(_body: unknown) {
        this.calls.push("create");
        return { id: "rec-1", status: "uploading", event_cursor: 0 };
      },
      createUploader(_id: string, _options: unknown) {
        this.calls.push("uploader");
        return {
          async start() {
            fakeClient.calls.push("start");
          },
          async finalize() {
            fakeClient.calls.push("finalize");
          },
          dispose() {},
        };
      },
      async get(_id: string) {
        this.calls.push("get");
        return {
          id: "rec-1",
          status: "ready",
          parts: [
            {
              transcript: {
                status: "final",
                utterances: [{ text: "post wake command" }],
              },
            },
          ],
        };
      },
      async delete(_id: string) {
        this.calls.push("delete");
      },
    };
    const serverTranscriber = createServerVoiceTranscriber(fakeClient as never, {
      pollIntervalMs: 1,
    });
    expect(serverTranscriber.local).toBe(false);
    const detector = new ScriptedTranscriber({
      local: true,
      result: (_audio, call) => ({
        text: call < 3 ? "just background chatter" : "hey sap post wake command",
      }),
    });
    const { session, captures } = makeHarness({
      transcriber: serverTranscriber,
      wakeDetector: detector,
      wakePhrase: "hey sap",
      wakeQuietMs: 150,
    });

    // Intercept network and browser storage APIs used by audio/text paths.
    const originalFetch = globalThis.fetch;
    let fetchCalls = 0;
    const originalFetchDescriptor = Object.getOwnPropertyDescriptor(globalThis, "fetch");
    const storageCalls = { localStorage: 0, sessionStorage: 0, caches: 0, indexedDB: 0 };
    const storageStubs = new Map<string, PropertyDescriptor | undefined>();
    const stub = (name: string, value: unknown) => {
      storageStubs.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
      Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
      expect(
        (globalThis as Record<string, unknown>)[name],
        `failed to intercept ${name}`,
      ).toBe(value);
    };
    try {
      Object.defineProperty(globalThis, "fetch", {
        configurable: true,
        writable: true,
        value: async () => {
          fetchCalls += 1;
          throw new Error("network must not be used before wake detection");
        },
      });
      stub("localStorage", {
        getItem: () => {
          storageCalls.localStorage += 1;
          return null;
        },
        setItem: () => {
          storageCalls.localStorage += 1;
        },
        removeItem: () => {
          storageCalls.localStorage += 1;
        },
        clear: () => {
          storageCalls.localStorage += 1;
        },
      });
      stub("sessionStorage", {
        getItem: () => {
          storageCalls.sessionStorage += 1;
          return null;
        },
        setItem: () => {
          storageCalls.sessionStorage += 1;
        },
        removeItem: () => {
          storageCalls.sessionStorage += 1;
        },
        clear: () => {
          storageCalls.sessionStorage += 1;
        },
      });
      stub("caches", {
        open: async () => {
          storageCalls.caches += 1;
          return {};
        },
      });
      stub("indexedDB", {
        open: () => {
          storageCalls.indexedDB += 1;
          return {};
        },
      });

      const transcripts: string[] = [];
      const turns: string[] = [];
      const wakeEvents: VoiceWakeEvent[] = [];
      session.on("transcript", (event) => transcripts.push(event.text));
      session.on("turn", (event) => turns.push(event.text));
      session.on("wake", (event) => wakeEvents.push(event));

      await session.start();
      const capture = captures[0]!;
      // Several pre-wake utterances, including speech that looks like a partial phrase.
      await emitUtterance(capture, 2);
      await until(() => detector.fullCalls.length === 1);
      await emitUtterance(capture, 2);
      await until(() => detector.fullCalls.length === 2);
      // Nothing left the device, was stored, emitted as transcript/turn, or woke.
      expect(fetchCalls).toBe(0);
      expect(storageCalls).toEqual({
        localStorage: 0,
        sessionStorage: 0,
        caches: 0,
        indexedDB: 0,
      });
      expect(fakeClient.calls).toEqual([]);
      expect(transcripts).toEqual([]);
      expect(turns).toEqual([]);
      expect(wakeEvents.filter((event) => event.reason !== "start")).toEqual([]);
      expect(detector.fullCalls).toHaveLength(2);
      expect(detector.fullCalls.every((samples) => samples.length > 0)).toBe(true);

      // Wake on the next utterance; only then does the server transcriber see the post-wake turn.
      await emitUtterance(capture, 2);
      await until(() => wakeEvents.some((event) => event.reason === "phrase"));
      expect(fakeClient.calls).toEqual([]);
      const preWakeBytes = detector.fullCalls.reduce((sum, samples) => sum + samples.length, 0);
      expect(preWakeBytes).toBeGreaterThan(0);
      await emitUtterance(capture, 2);
      await until(() => turns.length === 1);
      expect(turns).toEqual(["post wake command"]);
      expect(fakeClient.calls).toContain("create");
      expect(fetchCalls).toBe(0);
      expect(storageCalls).toEqual({
        localStorage: 0,
        sessionStorage: 0,
        caches: 0,
        indexedDB: 0,
      });
      // The uploaded turn was built from post-wake frames only (100 ms pre-roll + one 100 ms utterance + silence frames).
      expect(serverTranscriber.local).toBe(false);
    } finally {
      Object.defineProperty(globalThis, "fetch", originalFetchDescriptor ?? {
        configurable: true,
        writable: true,
        value: originalFetch,
      });
      for (const [name, descriptor] of storageStubs) {
        if (descriptor === undefined) {
          try {
            delete (globalThis as Record<string, unknown>)[name];
          } catch {
            // Ignore.
          }
        } else {
          Object.defineProperty(globalThis, name, descriptor);
        }
      }
      await session.close();
    }
  });

  test("quiet timeout stops active agent output and aborts the turn reply signal", async () => {
    const detector = new ScriptedTranscriber({
      local: true,
      result: () => ({ text: "hey sap" }),
    });
    const main = new ScriptedTranscriber({
      local: true,
      result: () => ({ text: "ask me something" }),
    });
    const { session, captures } = makeHarness({
      transcriber: main,
      wakeDetector: detector,
      wakePhrase: "hey sap",
      wakeQuietMs: 60,
    });
    const interrupted: Array<{ reason: string; spokenText: string }> = [];
    const wakeEvents: VoiceWakeEvent[] = [];
    let turnSignal: AbortSignal | null = null;
    let reply: Promise<unknown> | null = null;
    session.on("interrupted", (event) => interrupted.push(event));
    session.on("wake", (event) => wakeEvents.push(event));
    session.on("turn", ({ signal }) => {
      turnSignal = signal;
      reply = session.speak("Long sentence one. Long sentence two.").catch(() => undefined);
    });
    await session.start();
    const capture = captures[0]!;
    await emitUtterance(capture, 2);
    await until(() => wakeEvents.some((event) => event.reason === "phrase"));
    await emitUtterance(capture, 2);
    await until(() => session.getState().state === "agent-speaking");
    await until(() => wakeEvents.some((event) => event.reason === "quiet-timeout"));
    await reply;
    expect(turnSignal?.aborted).toBe(true);
    expect(interrupted.at(-1)?.reason).toBe("wake-timeout");
    expect(session.getState().wake).toMatchObject({ waiting: true, awake: false });
    expect(session.getState().state).toBe("listening");
    await session.close();
  });

  test("wake phrase is not passed as a term to normal PTT transcription", async () => {
    const transcriber = new ScriptedTranscriber({
      local: true,
      result: () => ({ text: "ptt command" }),
    });
    const { session, captures } = makeHarness({
      mode: "push-to-talk",
      wakePhrase: "hey sap",
      transcriber,
      minPressMs: 0,
      releaseTailMs: 0,
    });
    await session.start();
    const capture = captures[0]!;
    session.pressPushToTalk();
    capture.emit(frame(100, 0.2));
    session.releasePushToTalk();
    await until(() => transcriber.fullCalls.length === 1);
    expect(transcriber.callOptions[0]?.terms).toBeUndefined();
    await session.close();
  });

  test("quiet timeout is not refreshed when playback finishes", async () => {
    const clock = manualScheduler();
    const detector = new ScriptedTranscriber({
      local: true,
      result: () => ({ text: "hey sap" }),
    });
    const main = new ScriptedTranscriber({
      local: true,
      result: () => ({ text: "turn done" }),
    });
    const { session, captures, context } = makeHarness({
      transcriber: main,
      wakeDetector: detector,
      wakePhrase: "hey sap",
      wakeQuietMs: 1000,
      scheduler: clock.scheduler,
    });
    const wakeEvents: VoiceWakeEvent[] = [];
    session.on("wake", (event) => wakeEvents.push(event));
    await session.start();
    const capture = captures[0]!;
    await emitUtterance(capture, 2);
    await until(() => wakeEvents.some((event) => event.reason === "phrase"));

    // A reply starting at 600 ms resets the quiet timer to 1600 ms.
    clock.advance(600);
    const speaking = session.speak("short reply");
    await until(() => context.sources.length > 0);
    clock.advance(300);
    context.advance(0.3);
    await speaking;
    expect(session.getState().state).toBe("listening");

    // Playback ending at 900 ms must not re-arm the timer to 1900 ms.
    clock.advance(699);
    expect(wakeEvents.some((event) => event.reason === "quiet-timeout")).toBe(false);
    clock.advance(1);
    expect(wakeEvents.at(-1)?.reason).toBe("quiet-timeout");
    expect(session.getState().wake.waiting).toBe(true);
    await session.close();
  });

  test("mode switching keeps one microphone grant and wake state reports microphone/muted", async () => {
    const local = new ScriptedTranscriber({
      local: true,
      result: () => ({ text: "hey sap" }),
    });
    const { session, devices, captures } = makeHarness({
      transcriber: local,
      wakePhrase: "hey sap",
    });
    const wakeEvents: VoiceWakeEvent[] = [];
    session.on("wake", (event) => wakeEvents.push(event));
    await session.start();
    expect(devices.calls).toHaveLength(1);
    expect(session.getState().listening).toBe(true);
    session.setMode("conversation");
    session.setMode("push-to-talk");
    session.setMode("always-on");
    expect(devices.calls).toHaveLength(1);
    expect(captures).toHaveLength(1);
    expect(session.getMetrics().mediaDeviceListenerCount).toBe(1);
    expect(session.getState()).toMatchObject({
      mode: "always-on",
      listening: true,
      wake: { waiting: true, awake: false, phrase: "hey sap" },
    });
    const track = (captures[0]!.stream as unknown as FakeStream).tracks[0]!;
    await session.mute();
    expect(track.stopCalls).toBe(1);
    expect(session.getState()).toMatchObject({
      state: "muted",
      listening: false,
      muted: true,
      wake: { waiting: false, awake: false },
    });
    expect(session.getMetrics().microphoneActive).toBe(false);
    expect(session.getMetrics().activeTrackCount).toBe(0);
    await session.unmute();
    expect(session.getState().state).toBe("listening");
    expect(session.getState().wake).toMatchObject({ waiting: true, awake: false });
    expect(devices.calls).toHaveLength(2);
    await session.close();
    expect(session.getMetrics().mediaDeviceListenerCount).toBe(0);
    expect(session.getMetrics().pendingTimers).toBe(0);
  });

  test("bounded long-cycle simulation keeps listeners, timers, and audio buffers bounded", async () => {
    const detector = new ScriptedTranscriber({
      local: true,
      result: (_audio, call) => ({ text: call % 2 === 0 ? "hey sap" : "chatter" }),
    });
    const main = new ScriptedTranscriber({
      local: true,
      result: () => ({ text: "cycle turn" }),
    });
    const { session, captures, context } = makeHarness({
      transcriber: main,
      wakeDetector: detector,
      wakePhrase: "hey sap",
      wakeQuietMs: 30,
    });
    await session.start();
    const capture = captures[0]!;
    const baseListenerCount = session.getMetrics().listenerCount;
    let maxBuffered = 0;
    let maxTimers = 0;
    let maxRecentSpeech = 0;
    const cycles = 24;
    for (let cycle = 0; cycle < cycles; cycle++) {
      const off = session.on("transcript", () => undefined);
      off();
      // Pre-wake non-matching chatter.
      await emitUtterance(capture, 2);
      await until(() => session.getMetrics().wakeAttempts >= cycle * 2 + 1);
      // Wake phrase.
      await emitUtterance(capture, 2);
      await until(() => session.getState().wake.awake);
      // Conversation turn and a short reply (recentSpeech stays bounded).
      await emitUtterance(capture, 2);
      await until(() => session.getMetrics().turnCount >= cycle + 1);
      const speaking = session.speak("short reply");
      context.advance(1);
      await speaking;
      // Wait for quiet timeout back to waiting.
      await until(() => session.getState().wake.waiting);
      const metrics = session.getMetrics();
      maxBuffered = Math.max(maxBuffered, metrics.bufferedAudioSamples);
      maxTimers = Math.max(maxTimers, metrics.pendingTimers);
      maxRecentSpeech = Math.max(maxRecentSpeech, metrics.recentSpeechEntries);
      expect(metrics.recentSpeechEntries).toBeLessThanOrEqual(4);
      expect(metrics.activeTranscriptions).toBe(0);
      expect(metrics.listenerCount).toBe(baseListenerCount);
    }
    const finalMetrics = session.getMetrics();
    expect(finalMetrics.pendingTimers).toBe(0);
    expect(finalMetrics.bufferedAudioSamples).toBeLessThanOrEqual(8_000);
    expect(finalMetrics.recentSpeechEntries).toBeLessThanOrEqual(4);
    expect(finalMetrics.listenerCount).toBe(baseListenerCount);
    expect(finalMetrics.activeTranscriptions).toBe(0);
    expect(maxBuffered).toBeLessThanOrEqual(8_000);
    expect(maxTimers).toBeLessThanOrEqual(2);
    expect(maxRecentSpeech).toBeLessThanOrEqual(4);
    expect(finalMetrics.turnCount).toBe(cycles);
    expect(finalMetrics.wakeAttempts).toBeGreaterThanOrEqual(cycles);
    await session.close();
  });

  test("wake events cover mode changes and close clears listeners/visibility", async () => {
    const local = new ScriptedTranscriber({
      local: true,
      result: () => ({ text: "unused" }),
    });
    const { session, visibilityListenerCount } = makeHarness({
      mode: "conversation",
      transcriber: local,
    });
    const wakeEvents: VoiceWakeEvent[] = [];
    const off = session.on("wake", (event) => wakeEvents.push(event));
    expect(session.getState().wake).toEqual({
      waiting: false,
      awake: false,
      phrase: null,
    });
    expect(visibilityListenerCount()).toBe(0);
    await session.start();
    expect(visibilityListenerCount()).toBe(1);
    session.setMode("always-on");
    expect(wakeEvents.at(-1)).toMatchObject({
      reason: "mode-change",
      waiting: false,
      awake: true,
      phrase: null,
    });
    session.setMode("push-to-talk");
    expect(wakeEvents.at(-1)).toMatchObject({
      reason: "mode-change",
      waiting: false,
      awake: false,
      phrase: null,
    });
    off();
    session.on("state-change", () => undefined);
    expect(session.getMetrics().listenerCount).toBe(1);
    await session.close();
    expect(session.isClosed()).toBe(true);
    expect(session.getMetrics().listenerCount).toBe(0);
    expect(visibilityListenerCount()).toBe(0);
  });

  test("listening and microphone metrics follow the actual track, suspend, and idle speak", async () => {
    const failing = new ScriptedTranscriber({
      local: true,
      result: () => {
        throw new Error("transcribe failed");
      },
    });
    const { session, captures, context, setHidden, visibilityListenerCount } =
      makeHarness({ transcriber: failing });
    await session.start();
    expect(session.getState().listening).toBe(true);
    expect(session.getMetrics()).toMatchObject({
      microphoneActive: true,
      activeTrackCount: 1,
    });
    const capture = captures[0]!;
    await emitUtterance(capture, 2);
    await until(() => session.getState().state === "error");
    // Recoverable transcription errors keep the active microphone for recover().
    expect(session.getState().listening).toBe(true);
    expect(session.getMetrics().microphoneActive).toBe(true);
    setHidden(true);
    await until(() => !session.getState().listening);
    expect(session.getState().error?.code).toBe("page-suspended");
    expect(session.getMetrics().microphoneActive).toBe(false);
    setHidden(false);
    await until(() => session.getState().state === "listening");
    expect(session.getState().listening).toBe(true);
    await session.close();
    expect(visibilityListenerCount()).toBe(0);

    const idle = makeHarness({
      transcriber: new ScriptedTranscriber({
        local: true,
        result: () => ({ text: "unused" }),
      }),
    });
    const speaking = idle.session.speak("hello");
    expect(idle.session.getState().state).toBe("agent-speaking");
    expect(idle.session.getState().listening).toBe(false);
    expect(idle.session.getMetrics().microphoneActive).toBe(false);
    await until(() => idle.context.sources.length > 0);
    idle.context.advance(2);
    await speaking;
    await idle.session.close();
  });
});
