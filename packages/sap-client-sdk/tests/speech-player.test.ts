import { expect, test } from "bun:test";
import {
  SpeechPlayer,
  type AudioBufferLike,
  type AudioBufferSourceLike,
  type AudioContextLike,
  type AudioParamLike,
  type GainNodeLike,
  type SpeechChunk,
  type SpeechSynthesizer,
  type VoiceInfo,
} from "../src/speech";

class FakeAudioParam implements AudioParamLike {
  value = 1;
  events: Array<{ type: string; value: number; time: number }> = [];
  cancelScheduledValues(time: number): void {
    this.events.push({ type: "cancel", value: 0, time });
  }
  setValueAtTime(value: number, time: number): void {
    this.events.push({ type: "set", value, time });
  }
  linearRampToValueAtTime(value: number, time: number): void {
    this.events.push({ type: "ramp", value, time });
  }
}

class FakeGain implements GainNodeLike {
  gain = new FakeAudioParam();
  connected: unknown[] = [];
  disconnected = false;
  connect(destination: unknown): unknown {
    this.connected.push(destination);
    return destination;
  }
  disconnect(): void {
    this.disconnected = true;
  }
}

class FakeSource implements AudioBufferSourceLike {
  buffer: AudioBufferLike | null = null;
  onended: (() => void) | null = null;
  connected: unknown[] = [];
  starts: number[] = [];
  stops: number[] = [];
  disconnected = false;
  ended = false;
  endAt = 0;
  connect(destination: unknown): unknown {
    this.connected.push(destination);
    return destination;
  }
  disconnect(): void {
    this.disconnected = true;
  }
  start(when = 0): void {
    this.starts.push(when);
    this.endAt = when + (this.buffer?.duration ?? 0);
  }
  stop(when = 0): void {
    this.stops.push(when);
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
  private pendingResume: Array<() => void> = [];
  private blocked = false;

  createBuffer(_channels: number, length: number, sampleRate: number): AudioBufferLike {
    const data = new Float32Array(length);
    return {
      duration: length / sampleRate,
      getChannelData: () => data,
    };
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
    if (this.blocked) {
      await new Promise<void>((resolve) => {
        this.pendingResume.push(resolve);
      });
    }
    this.state = "running";
  }
  async suspend(): Promise<void> {
    this.suspends += 1;
    this.state = "suspended";
  }
  blockAutoplay(): void {
    this.blocked = true;
    this.state = "suspended";
  }
  unlock(): void {
    this.blocked = false;
    this.state = "running";
    const pending = this.pendingResume;
    this.pendingResume = [];
    for (const resolve of pending) resolve();
  }
  advance(seconds: number): void {
    this.currentTime += seconds;
    for (const source of this.sources) {
      if (source.startedAndEnded(this.currentTime)) {
        const callback = source.onended;
        source.onended = null;
        callback?.();
      }
    }
  }
}

// Attach a helper so `advance` can fire ended callbacks once per source.
declare module "../src/speech" {
  interface AudioBufferSourceLike {
    startedAndEnded?(currentTime: number): boolean;
  }
}
FakeSource.prototype.startedAndEnded = function (currentTime: number): boolean {
  if (this.ended || this.starts.length === 0 || this.onended === null) return false;
  if (this.endAt <= currentTime + 1e-9) {
    this.ended = true;
    return true;
  }
  return false;
};

async function flush(): Promise<void> {
  await new Promise<void>((resolve) => setTimeout(resolve, 0));
}

const VOICE: VoiceInfo = {
  id: "default",
  name: "Default",
  language: "en",
  license: "Apache-2.0",
};

function scriptedSynthesizer(
  chunks: SpeechChunk[] | ((signal?: AbortSignal) => AsyncIterable<SpeechChunk>),
  sampleRate = 1000,
): SpeechSynthesizer & { signal?: AbortSignal } {
  const synth: SpeechSynthesizer & { signal?: AbortSignal } = {
    languages: ["en"],
    voices: [VOICE],
    sampleRate,
    async *stream(_text, options) {
      synth.signal = options?.signal;
      if (typeof chunks === "function") {
        for await (const chunk of chunks(options?.signal)) yield chunk;
        return;
      }
      for (const chunk of chunks) yield chunk;
    },
    async close() {},
  };
  return synth;
}

function chunkOf(seconds: number, text?: string, sampleRate = 1000): SpeechChunk {
  return {
    audio: new Float32Array(Math.round(seconds * sampleRate)).fill(0.25),
    sampleRate,
    ...(text === undefined ? {} : { text }),
  };
}

test("gapless scheduling reports sentence-accurate heard text", async () => {
  const context = new FakeAudioContext();
  const player = new SpeechPlayer({ audioContext: context });
  const synth = scriptedSynthesizer([
    chunkOf(0.1, "Hello world."),
    chunkOf(0.1, "Hello world."),
    chunkOf(0.1, "Second sentence."),
  ]);
  const playPromise = player.play(synth, "Hello world. Second sentence.");
  await flush();
  expect(player.getState().state).toBe("playing");
  expect(context.sources.map((source) => source.starts)).toEqual([[0], [0.1], [0.2]]);
  expect(player.getState().heardText).toBe("");

  context.advance(0.25);
  expect(player.getState().heardText).toBe("Hello world.");
  context.advance(0.05);
  const result = await playPromise;
  expect(result.state).toBe("ended");
  expect(result.heardText).toBe("Hello world. Second sentence.");
  expect(player.getState().queuedSources).toBe(0);
});

test("pause, resume, and fade-out control playback", async () => {
  const context = new FakeAudioContext();
  const player = new SpeechPlayer({ audioContext: context });
  const playPromise = player.play(scriptedSynthesizer([chunkOf(1, "One.")]), "One.");
  await flush();
  player.pause();
  expect(player.getState()).toMatchObject({ state: "paused", paused: true });
  expect(context.state).toBe("suspended");
  expect(context.suspends).toBe(1);

  await player.resume();
  expect(player.getState()).toMatchObject({ state: "playing", paused: false });
  expect(context.state).toBe("running");

  const faded = await player.fadeOut(50);
  expect(faded.state).toBe("stopped");
  expect(context.sources[0]!.stops).toEqual([0.05]);
  expect(context.sources[0]!.disconnected).toBe(false);
  expect(context.gains[0]!.gain.events).toContainEqual({ type: "ramp", value: 0, time: 0.05 });
  expect((await playPromise).state).toBe("stopped");
});

test("immediate stop clears queued audio quickly and aborts the producer", async () => {
  const context = new FakeAudioContext();
  const player = new SpeechPlayer({ audioContext: context });
  let streamSignal: AbortSignal | undefined;
  const synth = scriptedSynthesizer(async function* (signal) {
    for (let index = 0; index < 200; index++) {
      yield chunkOf(1, `Sentence ${index}.`);
    }
    streamSignal = signal;
    await new Promise<void>((_resolve, reject) => {
      signal?.addEventListener(
        "abort",
        () => reject(new DOMException("aborted", "AbortError")),
        { once: true },
      );
    });
  });
  const playPromise = player.play(synth, "long text");
  await flush();
  expect(context.sources).toHaveLength(200);
  expect(player.getState().queuedSources).toBe(200);

  const started = performance.now();
  const snapshot = player.stop();
  const stopLatencyMs = performance.now() - started;
  expect(stopLatencyMs).toBeLessThan(5);
  expect(snapshot).toMatchObject({ state: "stopped", queuedSources: 0, autoplayBlocked: false });
  expect(player.getState().queuedSources).toBe(0);
  expect(context.sources.every((source) => source.stops.length === 1 && source.stops[0] === 0)).toBe(
    true,
  );
  expect(context.sources.every((source) => source.onended === null)).toBe(true);
  expect(streamSignal?.aborted).toBe(true);
  expect((await playPromise).state).toBe("stopped");
});

test("reports autoplay-blocked state and clears it when resumed", async () => {
  const context = new FakeAudioContext();
  context.blockAutoplay();
  const player = new SpeechPlayer({ audioContext: context });
  const states: string[] = [];
  player.subscribe((snapshot) => states.push(`${snapshot.state}:${snapshot.autoplayBlocked}`));
  const playPromise = player.play(scriptedSynthesizer([chunkOf(0.5, "Blocked.")]), "Blocked.");
  await new Promise((resolve) => setTimeout(resolve, 40));
  expect(player.getState()).toMatchObject({
    state: "blocked",
    autoplayBlocked: true,
    queuedSources: 1,
  });
  expect(states).toContain("blocked:true");

  context.unlock();
  await player.resume();
  await flush();
  expect(player.getState()).toMatchObject({ state: "playing", autoplayBlocked: false });
  player.stop();
  expect((await playPromise).state).toBe("stopped");
});

test("repeated identical sentences remain distinct in heard text", async () => {
  const context = new FakeAudioContext();
  const player = new SpeechPlayer({ audioContext: context });
  const synth = scriptedSynthesizer([
    { ...chunkOf(0.1, "Yes."), textId: "sentence-1" },
    { ...chunkOf(0.1, "Yes."), textId: "sentence-2" },
  ]);
  const playPromise = player.play(synth, "Yes. Yes.");
  await flush();
  context.advance(0.25);
  const result = await playPromise;
  expect(result.heardText).toBe("Yes. Yes.");
});

test("a suspended context that resumes normally does not emit a spurious blocked state", async () => {
  const context = new FakeAudioContext();
  context.state = "suspended";
  const player = new SpeechPlayer({ audioContext: context });
  const states: string[] = [];
  player.subscribe((snapshot) => states.push(snapshot.state));
  const playPromise = player.play(scriptedSynthesizer([chunkOf(0.1, "Quick.")]), "Quick.");
  await flush();
  expect(states).not.toContain("blocked");
  expect(player.getState().autoplayBlocked).toBe(false);
  context.advance(0.2);
  await playPromise;
});

test("blocked playback with an empty stream still resolves as ended", async () => {
  const context = new FakeAudioContext();
  context.blockAutoplay();
  const player = new SpeechPlayer({ audioContext: context });
  const result = await player.play(scriptedSynthesizer([], 1000), "");
  expect(result.state).toBe("ended");
  expect(result.heardText).toBe("");
  expect(player.getState().autoplayBlocked).toBe(false);
});

test("external chunks are reported as heard without scheduling PCM or requiring AudioContext unlock", async () => {
  const context = new FakeAudioContext();
  context.blockAutoplay();
  const player = new SpeechPlayer({ audioContext: context });
  const synth = scriptedSynthesizer(
    [{ audio: new Float32Array(0), sampleRate: 0, text: "Spoken by browser.", external: true }],
    0,
  );
  const result = await player.play(synth, "Spoken by browser.");
  expect(result.state).toBe("ended");
  expect(result.heardText).toBe("Spoken by browser.");
  expect(context.sources).toHaveLength(0);
});

test("synthesizer failures reject the play promise and stop scheduled audio", async () => {
  const context = new FakeAudioContext();
  const player = new SpeechPlayer({ audioContext: context });
  const synth = scriptedSynthesizer(async function* () {
    yield chunkOf(0.5, "Partial.");
    throw new Error("synthesis exploded");
  });
  const error = await player.play(synth, "Partial.").catch((cause: unknown) => cause);
  expect(error).toBeInstanceOf(Error);
  expect((error as Error).message).toBe("synthesis exploded");
  expect(context.sources[0]?.stops).toEqual([0]);
  expect(player.getState()).toMatchObject({ state: "idle", queuedSources: 0 });
});

test("stop reports completed sentences as heard and partial text as spoken", async () => {
  const context = new FakeAudioContext();
  const player = new SpeechPlayer({ audioContext: context });
  const synth = scriptedSynthesizer(async function* () {
    yield { ...chunkOf(0.1, "First sentence."), textId: "sentence-1" };
    yield { ...chunkOf(1, "Second sentence."), textId: "sentence-2" };
    await new Promise<void>(() => {});
  });
  const playPromise = player.play(synth, "First sentence. Second sentence.");
  await flush();
  context.advance(0.5);
  expect(player.getState()).toMatchObject({
    heardText: "First sentence.",
    spokenText: "First sentence. Second sentence.",
  });
  const snapshot = player.stop();
  expect(snapshot).toMatchObject({
    state: "stopped",
    heardText: "First sentence.",
    spokenText: "First sentence. Second sentence.",
  });
  expect((await playPromise).heardText).toBe("First sentence.");
});

test("stop counts a fully played sentence even when the stream has not finalized it", async () => {
  const context = new FakeAudioContext();
  const player = new SpeechPlayer({ audioContext: context });
  const synth = scriptedSynthesizer(async function* () {
    yield { ...chunkOf(0.1, "Only sentence."), textId: "sentence-1" };
    await new Promise<void>(() => {});
  });
  const playPromise = player.play(synth, "Only sentence.");
  await flush();
  context.advance(0.2);
  expect(player.getState().heardText).toBe("");
  const snapshot = player.stop();
  expect(snapshot).toMatchObject({
    heardText: "Only sentence.",
    spokenText: "Only sentence.",
  });
  expect((await playPromise).heardText).toBe("Only sentence.");
});

test("pause during loading keeps new chunks paused until resume", async () => {
  const context = new FakeAudioContext();
  const player = new SpeechPlayer({ audioContext: context });
  let release!: () => void;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const synth = scriptedSynthesizer(async function* () {
    await gate;
    yield { ...chunkOf(0.2, "Loaded."), textId: "sentence-1" };
  });
  const playPromise = player.play(synth, "Loaded.");
  await flush();
  expect(player.getState().state).toBe("loading");
  player.pause();
  expect(player.getState()).toMatchObject({ state: "paused", paused: true });
  release();
  await flush();
  expect(player.getState()).toMatchObject({ state: "paused", paused: true });
  expect(context.sources).toHaveLength(1);
  await player.resume();
  expect(player.getState()).toMatchObject({ state: "playing", paused: false });
  context.advance(0.3);
  const result = await playPromise;
  expect(result.heardText).toBe("Loaded.");
});
