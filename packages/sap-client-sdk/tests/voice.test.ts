import { describe, expect, test } from "bun:test";
import { createLocalVoiceTranscriber } from "../src/local-entry";
import { createVoiceSession } from "../src/voice";
import { createServerVoiceTranscriber } from "../src/voice-server";
import {
  VoiceSessionError,
  type VoicePcmCapture,
  type VoicePcmFrame,
  type VoiceSessionOptions,
  type VoiceTranscriber,
  type VoiceTranscriptUpdate,
  type VoiceTranscriptionResult,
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

  public unplug(): void {
    this.readyState = "ended";
    for (const listener of [...(this.listeners.get("ended") ?? [])]) listener();
  }

  public listenerCount(type: string): number {
    return this.listeners.get(type)?.size ?? 0;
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
  public running = false;
  private pausedState = false;

  public constructor(
    public readonly stream: MediaStream,
    private readonly onFrame: (frame: VoicePcmFrame) => void,
  ) {}

  public async start(): Promise<void> {
    this.started += 1;
    this.running = true;
  }

  public async stop(): Promise<void> {
    this.stopped += 1;
    this.running = false;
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
    if (!this.running || this.pausedState) return;
    const frame: VoicePcmFrame = {
      samples,
      sampleRate: 16_000,
      startMs: 0,
      endMs: Math.round((samples.length / 16_000) * 1000),
      streamId: 0,
      channelIndex: 0,
    };
    this.onFrame(frame);
  }
}

class FakeTranscriber implements VoiceTranscriber {
  public readonly supportsStreaming = true;
  public resultText = "full transcript";
  public readonly fullCalls: Float32Array[] = [];
  public readonly streamFrames: VoicePcmFrame[][] = [];
  public streamStarted = 0;
  public streamEnded = 0;
  public closeCalls = 0;
  public fullError: Error | null = null;
  public fullUpdates: VoiceTranscriptUpdate[] = [];
  public streamUpdatesPerFrame = true;

  public async *transcribeStream(
    frames: AsyncIterable<VoicePcmFrame>,
    options?: { signal?: AbortSignal },
  ): AsyncIterable<VoiceTranscriptUpdate> {
    this.streamStarted += 1;
    const received: VoicePcmFrame[] = [];
    this.streamFrames.push(received);
    try {
      for await (const frame of frames) {
        received.push(frame);
        if (options?.signal?.aborted === true) return;
        if (this.streamUpdatesPerFrame) {
          yield { text: `partial ${received.length}`, final: false };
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
    if (this.fullUpdates.length > 0) {
      for (const update of this.fullUpdates) options?.onUpdate?.(update);
    }
    if (options?.signal?.aborted === true) {
      throw new DOMException("aborted", "AbortError");
    }
    if (this.fullError !== null) throw this.fullError;
    return { text: this.resultText };
  }

  public async close(): Promise<void> {
    this.closeCalls += 1;
  }
}

interface FakeDevicesHandle {
  devices: {
    getUserMedia(constraints: MediaStreamConstraints): Promise<MediaStream>;
    addEventListener(type: string, listener: () => void): void;
    removeEventListener(type: string, listener: () => void): void;
  };
  calls: MediaStreamConstraints[];
  listeners: Map<string, Set<() => void>>;
  fireDeviceChange(): void;
}

function fakeDevices(
  handler: (constraints: MediaStreamConstraints, call: number) => Promise<MediaStream> = async () =>
    new FakeStream([new FakeTrack()]) as unknown as MediaStream,
): FakeDevicesHandle {
  const calls: MediaStreamConstraints[] = [];
  const listeners = new Map<string, Set<() => void>>();
  let call = 0;
  return {
    calls,
    listeners,
    devices: {
      async getUserMedia(constraints) {
        calls.push(constraints);
        call += 1;
        return handler(constraints, call);
      },
      addEventListener(type, listener) {
        let set = listeners.get(type);
        if (set === undefined) {
          set = new Set();
          listeners.set(type, set);
        }
        set.add(listener);
      },
      removeEventListener(type, listener) {
        listeners.get(type)?.delete(listener);
      },
    },
    fireDeviceChange() {
      for (const listener of [...(listeners.get("devicechange") ?? [])]) listener();
    },
  };
}

function fakeVisibility(): {
  visibility: {
    readonly hidden: boolean;
    subscribe(listener: (hidden: boolean) => void): () => void;
  };
  setHidden(hidden: boolean): void;
  listenerCount(): number;
} {
  let hidden = false;
  const listeners = new Set<(hidden: boolean) => void>();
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
    setHidden(next) {
      if (hidden === next) return;
      hidden = next;
      for (const listener of [...listeners]) listener(next);
    },
    listenerCount() {
      return listeners.size;
    },
  };
}

function frame(value: number, samples = 160): Float32Array {
  return new Float32Array(samples).fill(value);
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function deferred<T>(): {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (error: unknown) => void;
} {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

async function until(predicate: () => boolean, timeoutMs = 1500): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!predicate()) {
    if (Date.now() > deadline) throw new Error("condition timed out");
    await sleep(5);
  }
}

function harness(overrides: Partial<VoiceSessionOptions> = {}) {
  const captures: FakeCapture[] = [];
  const devices = fakeDevices();
  const visibility = fakeVisibility();
  const transcriber = overrides.transcriber ?? new FakeTranscriber();
  const session = createVoiceSession({
    transcriber,
    mediaDevices: devices.devices,
    createCapture: (stream, onFrame) => {
      const capture = new FakeCapture(stream, onFrame);
      captures.push(capture);
      return capture;
    },
    visibility: visibility.visibility,
    preRollMs: 200,
    releaseTailMs: 30,
    minPressMs: 20,
    ...overrides,
  });
  return { session, captures, devices, visibility, transcriber };
}

function stateEvents(session: ReturnType<typeof createVoiceSession>): string[] {
  const states: string[] = [];
  session.on("state-change", (event) => states.push(`${event.previous}->${event.state}`));
  return states;
}

describe("voice session push-to-talk", () => {
  test("transitions states, emits explicit changes, and runs live partials plus full pass", async () => {
    const { session, captures, transcriber } = harness();
    const states = stateEvents(session);
    const transcripts: Array<{ text: string; final: boolean }> = [];
    const turns: string[] = [];
    session.on("transcript", (event) => transcripts.push({ text: event.text, final: event.final }));
    session.on("turn", (event) => turns.push(event.text));

    await session.start();
    expect(session.getState().state).toBe("listening");

    session.pressPushToTalk();
    expect(session.getState().state).toBe("user-speaking");
    await sleep(35);
    captures[0]!.emit(frame(0.2));
    await until(() => transcripts.some((entry) => entry.text.startsWith("partial")));
    expect(transcriber.streamStarted).toBe(1);

    session.releasePushToTalk();
    captures[0]!.emit(frame(0.3));
    await until(() => turns.length === 1);
    await until(() => session.getState().state === "listening");

    expect(turns).toEqual(["full transcript"]);
    expect(transcriber.fullCalls).toHaveLength(1);
    expect(transcripts.some((entry) => entry.final && entry.text === "full transcript")).toBe(true);
    expect(states).toEqual([
      "idle->listening",
      "listening->user-speaking",
      "user-speaking->thinking",
      "thinking->listening",
    ]);
  });

  test("keeps pre-roll and release tail in the full-pass audio", async () => {
    const { session, captures, transcriber } = harness({
      preRollMs: 200,
      releaseTailMs: 40,
      minPressMs: 20,
    });
    const turnText = new Promise<string>((resolve) => session.on("turn", (event) => resolve(event.text)));
    await session.start();
    const capture = captures[0]!;
    capture.emit(frame(0.1));
    capture.emit(frame(0.15));
    session.pressPushToTalk();
    await sleep(30);
    capture.emit(frame(0.2));
    session.releasePushToTalk();
    capture.emit(frame(0.3));

    expect(await turnText).toBe("full transcript");
    const audio = transcriber.fullCalls[0]!;
    expect(audio).toHaveLength(640);
    expect(audio[0]).toBeCloseTo(0.1, 5);
    expect(audio[160]).toBeCloseTo(0.15, 5);
    expect(audio[320]).toBeCloseTo(0.2, 5);
    expect(audio[480]).toBeCloseTo(0.3, 5);
  });

  test("ignores accidental taps without starting streaming or a full pass", async () => {
    const { session, captures, transcriber } = harness({ minPressMs: 100 });
    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    captures[0]!.emit(frame(0.1));
    session.pressPushToTalk();
    session.releasePushToTalk();
    await sleep(130);
    expect(session.getState().state).toBe("listening");
    expect(transcriber.streamStarted).toBe(0);
    expect(transcriber.fullCalls).toHaveLength(0);
    expect(turns).toEqual([]);
  });

  test("supports toggle activation and explicit toggle", async () => {
    const { session, captures, transcriber } = harness({ activation: "toggle" });
    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    expect(session.pressPushToTalk()).toBe(true);
    await sleep(30);
    session.releasePushToTalk();
    await sleep(45);
    expect(session.getState().state).toBe("user-speaking");
    expect(turns).toEqual([]);
    expect(session.pressPushToTalk()).toBe(false);
    captures[0]!.emit(frame(0.2));
    await until(() => turns.length === 1);
    expect(transcriber.fullCalls).toHaveLength(1);
    expect(turns).toEqual(["full transcript"]);
  });

  test("reuses the stream and track across mode changes without re-requesting permission", async () => {
    const { session, captures, devices } = harness();
    await session.start();
    const track = (devices.calls.length === 1
      ? (captures[0]!.stream as unknown as FakeStream).tracks[0]
      : undefined)!;
    expect(devices.calls).toHaveLength(1);
    expect(track.stopCalls).toBe(0);

    const modes: string[] = [];
    session.on("state-change", (event) => modes.push(event.mode));
    session.setMode("conversation");
    session.setMode("always-on");
    session.setMode("push-to-talk");
    devices.fireDeviceChange();
    await sleep(10);

    expect(devices.calls).toHaveLength(1);
    expect(captures).toHaveLength(1);
    expect(captures[0]!.started).toBe(1);
    expect(track.stopCalls).toBe(0);
    expect(session.mode).toBe("push-to-talk");
    expect(modes).toEqual(["conversation", "always-on", "push-to-talk"]);
    expect(devices.calls[0]).toEqual({
      video: false,
      audio: {
        echoCancellation: true,
        noiseSuppression: true,
        autoGainControl: true,
      },
    });
  });

  test("does not send audio before push-to-talk activation and cancels without uploading", async () => {
    const calls = {
      create: 0,
      uploaderStart: 0,
      finalize: 0,
      delete: 0,
    };
    const fakeClient = {
      async create() {
        calls.create += 1;
        return { id: "rec-1", status: "uploading", event_cursor: 0 };
      },
      createUploader() {
        return {
          async start() {
            calls.uploaderStart += 1;
          },
          async finalize() {
            calls.finalize += 1;
          },
          dispose() {},
        };
      },
      async get() {
        return { id: "rec-1", status: "ready", parts: [] };
      },
      async delete() {
        calls.delete += 1;
      },
    } as unknown as RecordingsClient;
    const transcriber = createServerVoiceTranscriber(fakeClient);
    const { session, captures } = harness({
      transcriber,
      preRollMs: 200,
      releaseTailMs: 40,
      minPressMs: 20,
    });
    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    captures[0]!.emit(frame(0.1));
    captures[0]!.emit(frame(0.2));
    await sleep(45);
    expect(calls.create).toBe(0);
    expect(calls.uploaderStart).toBe(0);

    session.pressPushToTalk();
    await sleep(30);
    captures[0]!.emit(frame(0.3));
    session.releasePushToTalk();
    session.cancel();
    await sleep(70);
    expect(calls.create).toBe(0);
    expect(calls.uploaderStart).toBe(0);
    expect(turns).toEqual([]);
    expect(session.getState().state).toBe("listening");
  });

  test("runs local adapter PTT with live partials and full-pass final text", async () => {
    const fullCalls: Float32Array[] = [];
    const local = {
      modelId: "fake",
      language: "en",
      async transcribe(audio: Float32Array | { samples: Float32Array; sampleRate?: number }) {
        const samples = audio instanceof Float32Array ? audio : audio.samples;
        fullCalls.push(samples.slice());
        return { text: "local final", words: [], updates: [] };
      },
      async *transcribeStream(frames: AsyncIterable<VoicePcmFrame>) {
        let count = 0;
        for await (const _frame of frames) {
          count += 1;
          yield { text: `local partial ${count}`, startMs: 0, endMs: 10 };
        }
      },
      getAudio() {
        return undefined;
      },
      async close() {},
    };
    const transcriber = createLocalVoiceTranscriber(local);
    const { session, captures } = harness({ transcriber });
    const transcripts: string[] = [];
    const turns: string[] = [];
    session.on("transcript", (event) => transcripts.push(event.text));
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    session.pressPushToTalk();
    await sleep(30);
    captures[0]!.emit(frame(0.2));
    await until(() => transcripts.some((text) => text.startsWith("local partial")));
    session.releasePushToTalk();
    await until(() => turns.length === 1);
    expect(fullCalls).toHaveLength(1);
    expect(turns).toEqual(["local final"]);
    expect(transcripts).toContain("local final");
  });

  test("runs server adapter PTT through create/upload/finalize/transcript/delete", async () => {
    const calls: Array<{ method: string; request?: Record<string, unknown> }> = [];
    let uploadedBytes = new Uint8Array();
    const fakeClient = {
      async create(request: Record<string, unknown>) {
        calls.push({ method: "create", request });
        return { id: "rec-server", status: "uploading", event_cursor: 0 };
      },
      createUploader(_id: string, options: { bytes: Uint8Array }) {
        uploadedBytes = options.bytes;
        return {
          async start() {
            calls.push({ method: "upload" });
          },
          async finalize() {
            calls.push({ method: "finalize" });
          },
          dispose() {},
        };
      },
      async get() {
        calls.push({ method: "get" });
        return {
          id: "rec-server",
          status: "ready",
          provisional: null,
          parts: [
            {
              status: "ready",
              transcript: {
                status: "final",
                utterances: [{ id: "u1", start_ms: 0, end_ms: 100, text: "server final" }],
              },
            },
          ],
        };
      },
      async delete() {
        calls.push({ method: "delete" });
      },
    } as unknown as RecordingsClient;
    const transcriber = createServerVoiceTranscriber(fakeClient, {
      title: "ptt",
      pollIntervalMs: 1,
    });
    const { session, captures } = harness({ transcriber });
    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    session.pressPushToTalk();
    await sleep(30);
    captures[0]!.emit(frame(0.2));
    session.releasePushToTalk();
    await until(() => turns.length === 1);

    expect(turns).toEqual(["server final"]);
    expect(calls[0]).toMatchObject({
      method: "create",
      request: { source: "upload", media_type: "audio/wav", title: "ptt" },
    });
    expect(calls.some((call) => call.method === "upload")).toBe(true);
    expect(calls.some((call) => call.method === "finalize")).toBe(true);
    expect(calls.at(-1)?.method).toBe("delete");
    expect(new TextDecoder().decode(uploadedBytes.slice(0, 4))).toBe("RIFF");
  });

  test("cancelling during thinking aborts an in-flight server upload and deletes the recording", async () => {
    let deleted = 0;
    const fakeClient = {
      async create() {
        return { id: "rec-cancel", status: "uploading", event_cursor: 0 };
      },
      createUploader() {
        return {
          async start() {},
          async finalize() {},
          dispose() {},
        };
      },
      async get() {
        return { id: "rec-cancel", status: "processing", provisional: null, parts: [] };
      },
      async delete() {
        deleted += 1;
      },
    } as unknown as RecordingsClient;
    const transcriber = createServerVoiceTranscriber(fakeClient, {
      pollIntervalMs: 5,
      timeoutMs: 10_000,
    });
    const { session, captures } = harness({ transcriber });
    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    session.pressPushToTalk();
    await sleep(30);
    captures[0]!.emit(frame(0.2));
    session.releasePushToTalk();
    await until(() => session.getState().state === "thinking");
    await sleep(20);
    session.cancel();
    await sleep(30);
    expect(session.getState().state).toBe("listening");
    expect(turns).toEqual([]);
    expect(deleted).toBe(1);
  });

  test("does not acquire while hidden and recovers when the page becomes visible", async () => {
    const track = new FakeTrack();
    const devices = fakeDevices(async () => new FakeStream([track]) as unknown as MediaStream);
    const visibility = fakeVisibility();
    visibility.setHidden(true);
    const captures: FakeCapture[] = [];
    const session = createVoiceSession({
      transcriber: new FakeTranscriber(),
      mediaDevices: devices.devices,
      createCapture: (stream, onFrame) => {
        const capture = new FakeCapture(stream, onFrame);
        captures.push(capture);
        return capture;
      },
      visibility: visibility.visibility,
    });
    await session.start();
    expect(session.getState().state).toBe("error");
    expect(session.getState().error?.code).toBe("page-suspended");
    expect(devices.calls).toHaveLength(0);
    expect(captures).toHaveLength(0);
    visibility.setHidden(false);
    await until(() => session.getState().state === "listening");
    expect(devices.calls).toHaveLength(1);
    expect(captures).toHaveLength(1);
    expect(captures[0]!.started).toBe(1);
    await session.close();
    expect(track.stopCalls).toBe(1);
  });

  test("mute or stop during a pending microphone request never leaves a live track", async () => {
    const pending = deferred<MediaStream>();
    const track = new FakeTrack();
    const muteDevices = fakeDevices(async () => pending.promise);
    const muteCaptures: FakeCapture[] = [];
    const muted = createVoiceSession({
      transcriber: new FakeTranscriber(),
      mediaDevices: muteDevices.devices,
      createCapture: (stream, onFrame) => {
        const capture = new FakeCapture(stream, onFrame);
        muteCaptures.push(capture);
        return capture;
      },
      visibility: fakeVisibility().visibility,
    });
    const starting = muted.start();
    await until(() => muteDevices.calls.length === 1);
    await muted.mute();
    expect(muted.getState().state).toBe("muted");
    pending.resolve(new FakeStream([track]) as unknown as MediaStream);
    await starting;
    expect(track.stopCalls).toBe(1);
    expect(muteCaptures).toHaveLength(0);
    expect(muted.getState().state).toBe("muted");
    await muted.close();

    const pendingStop = deferred<MediaStream>();
    const stopTrack = new FakeTrack();
    const stopDevices = fakeDevices(async () => pendingStop.promise);
    const stopCaptures: FakeCapture[] = [];
    const stopped = createVoiceSession({
      transcriber: new FakeTranscriber(),
      mediaDevices: stopDevices.devices,
      createCapture: (stream, onFrame) => {
        const capture = new FakeCapture(stream, onFrame);
        stopCaptures.push(capture);
        return capture;
      },
      visibility: fakeVisibility().visibility,
    });
    const startingStop = stopped.start();
    await until(() => stopDevices.calls.length === 1);
    await stopped.stop();
    pendingStop.resolve(new FakeStream([stopTrack]) as unknown as MediaStream);
    await startingStop;
    expect(stopTrack.stopCalls).toBe(1);
    expect(stopCaptures).toHaveLength(0);
    expect(stopped.getState().state).toBe("idle");
    await stopped.close();
  });

  test("concurrent start calls share one microphone request, and hidden unmute does not capture", async () => {
    const pending = deferred<MediaStream>();
    const sharedTrack = new FakeTrack();
    const devices = fakeDevices(async (_constraints, call) => {
      if (call === 1) return pending.promise;
      return new FakeStream([new FakeTrack()]) as unknown as MediaStream;
    });
    const visibility = fakeVisibility();
    const captures: FakeCapture[] = [];
    const session = createVoiceSession({
      transcriber: new FakeTranscriber(),
      mediaDevices: devices.devices,
      createCapture: (stream, onFrame) => {
        const capture = new FakeCapture(stream, onFrame);
        captures.push(capture);
        return capture;
      },
      visibility: visibility.visibility,
    });
    const first = session.start();
    const second = session.start();
    await until(() => devices.calls.length === 1);
    pending.resolve(new FakeStream([sharedTrack]) as unknown as MediaStream);
    await Promise.all([first, second]);
    expect(devices.calls).toHaveLength(1);
    expect(captures).toHaveLength(1);
    expect(sharedTrack.stopCalls).toBe(0);
    expect(session.getState().state).toBe("listening");

    await session.start();
    expect(session.getState().state).toBe("listening");
    expect(captures).toHaveLength(1);
    expect(session.getState().state).not.toBe("user-speaking");

    session.pressPushToTalk();
    await sleep(30);
    captures[0]!.emit(frame(0.2));
    await session.start();
    expect(session.getState().state).toBe("user-speaking");
    session.cancel();

    await session.mute();
    visibility.setHidden(true);
    await session.unmute();
    expect(session.getState().state).toBe("error");
    expect(session.getState().error?.code).toBe("page-suspended");
    expect(devices.calls).toHaveLength(1);
    visibility.setHidden(false);
    await until(() => session.getState().state === "listening");
    expect(devices.calls).toHaveLength(2);
    expect(captures).toHaveLength(2);
    await session.close();
  });

  test("restarts after stop and unmute after mute chain behind superseded pending requests", async () => {
    const first = deferred<MediaStream>();
    const second = deferred<MediaStream>();
    const devices = fakeDevices(async (_constraints, call) =>
      call === 1 ? first.promise : second.promise,
    );
    const captures: FakeCapture[] = [];
    const session = createVoiceSession({
      transcriber: new FakeTranscriber(),
      mediaDevices: devices.devices,
      createCapture: (stream, onFrame) => {
        const capture = new FakeCapture(stream, onFrame);
        captures.push(capture);
        return capture;
      },
      visibility: fakeVisibility().visibility,
    });
    const start1 = session.start();
    await until(() => devices.calls.length === 1);
    await session.stop();
    const start2 = session.start();
    expect(devices.calls).toHaveLength(1);
    const track1 = new FakeTrack();
    first.resolve(new FakeStream([track1]) as unknown as MediaStream);
    await start1;
    await until(() => devices.calls.length === 2);
    const track2 = new FakeTrack();
    second.resolve(new FakeStream([track2]) as unknown as MediaStream);
    await start2;
    expect(track1.stopCalls).toBe(1);
    expect(track2.stopCalls).toBe(0);
    expect(captures).toHaveLength(1);
    expect(session.getState().state).toBe("listening");
    await session.close();
    expect(track2.stopCalls).toBe(1);

    const third = deferred<MediaStream>();
    const fourth = deferred<MediaStream>();
    const devices2 = fakeDevices(async (_constraints, call) => {
      if (call === 1) return new FakeStream([new FakeTrack()]) as unknown as MediaStream;
      return call === 2 ? third.promise : fourth.promise;
    });
    const secondSession = createVoiceSession({
      transcriber: new FakeTranscriber(),
      mediaDevices: devices2.devices,
      createCapture: (stream, onFrame) => new FakeCapture(stream, onFrame),
      visibility: fakeVisibility().visibility,
    });
    await secondSession.start();
    await secondSession.mute();
    const unmute1 = secondSession.unmute();
    await until(() => devices2.calls.length === 2);
    await secondSession.mute();
    const unmute2 = secondSession.unmute();
    expect(devices2.calls).toHaveLength(2);
    const track3 = new FakeTrack();
    third.resolve(new FakeStream([track3]) as unknown as MediaStream);
    await unmute1;
    await until(() => devices2.calls.length === 3);
    expect(track3.stopCalls).toBe(1);
    const track4 = new FakeTrack();
    fourth.resolve(new FakeStream([track4]) as unknown as MediaStream);
    await unmute2;
    expect(track4.stopCalls).toBe(0);
    expect(secondSession.getState().state).toBe("listening");
    await secondSession.close();
    expect(track4.stopCalls).toBe(1);
  });

  test("fails promptly when the server marks the transcription failed", async () => {
    let deleted = 0;
    const fakeClient = {
      async create() {
        return { id: "rec-failed", status: "uploading", event_cursor: 0 };
      },
      createUploader() {
        return {
          async start() {},
          async finalize() {},
          dispose() {},
        };
      },
      async get() {
        return {
          id: "rec-failed",
          status: "failed",
          provisional: null,
          parts: [{ status: "failed", job_id: "job-9", job_status: "failed" }],
        };
      },
      async delete() {
        deleted += 1;
      },
    } as unknown as RecordingsClient;
    const transcriber = createServerVoiceTranscriber(fakeClient, {
      pollIntervalMs: 5,
      timeoutMs: 10_000,
    });
    const { session, captures } = harness({ transcriber });
    const errors: string[] = [];
    const turns: string[] = [];
    session.on("error", (error) => errors.push(error.code));
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    session.pressPushToTalk();
    await sleep(30);
    captures[0]!.emit(frame(0.2));
    session.releasePushToTalk();
    await until(() => session.getState().state === "error", 500);
    expect(session.getState().error?.code).toBe("transcription-failed");
    expect(session.getState().error?.message).toContain("job-9");
    expect(errors).toEqual(["transcription-failed"]);
    expect(turns).toEqual([]);
    expect(deleted).toBe(1);
    await session.close();
  });

  test("mute stops microphone tracks and unmute reacquires", async () => {
    const { session, captures, devices, transcriber } = harness();
    await session.start();
    const firstTrack = (captures[0]!.stream as unknown as FakeStream).tracks[0]!;
    expect(session.getState().muted).toBe(false);
    await session.mute();
    expect(session.getState()).toMatchObject({ state: "muted", muted: true });
    expect(firstTrack.stopCalls).toBe(1);
    expect(captures[0]!.stopped).toBe(1);
    expect(captures[0]!.stream.getAudioTracks()[0]!.stopCalls).toBe(1);
    expect(transcriber.fullCalls).toHaveLength(0);

    await session.unmute();
    await until(() => session.getState().state === "listening");
    expect(devices.calls).toHaveLength(2);
    expect(captures).toHaveLength(2);
    expect(captures[1]!.started).toBe(1);
    const secondTrack = (captures[1]!.stream as unknown as FakeStream).tracks[0]!;
    expect(secondTrack.stopCalls).toBe(0);
    await session.close();
    expect(secondTrack.stopCalls).toBe(1);
  });

  test("maps permission, missing microphone, unplug, and page suspension errors with recovery", async () => {
    const deniedDevices = fakeDevices(async () => {
      throw Object.assign(new Error("denied"), { name: "NotAllowedError" });
    });
    const deniedVis = fakeVisibility();
    const denied = createVoiceSession({
      transcriber: new FakeTranscriber(),
      mediaDevices: deniedDevices.devices,
      createCapture: (stream, onFrame) => new FakeCapture(stream, onFrame),
      visibility: deniedVis.visibility,
    });
    const errors: string[] = [];
    denied.on("error", (error) => errors.push(error.code));
    await expect(denied.start()).rejects.toMatchObject({ code: "permission-denied" });
    expect(denied.getState()).toMatchObject({ state: "error", muted: false });
    expect(denied.getState().error?.code).toBe("permission-denied");
    expect(errors).toEqual(["permission-denied"]);
    await denied.close();

    const missing = createVoiceSession({
      transcriber: new FakeTranscriber(),
      mediaDevices: fakeDevices(async () => new FakeStream([]) as unknown as MediaStream).devices,
      createCapture: (stream, onFrame) => new FakeCapture(stream, onFrame),
      visibility: fakeVisibility().visibility,
    });
    await expect(missing.start()).rejects.toBeInstanceOf(VoiceSessionError);
    expect(missing.getState().error?.code).toBe("no-microphone");
    await missing.close();

    const streams = [
      new FakeStream([new FakeTrack()]),
      new FakeStream([new FakeTrack()]),
    ];
    const devices = fakeDevices(async (_constraints, call) => streams[call - 1] as unknown as MediaStream);
    const visibility = fakeVisibility();
    const captures: FakeCapture[] = [];
    const session = createVoiceSession({
      transcriber: new FakeTranscriber(),
      mediaDevices: devices.devices,
      createCapture: (stream, onFrame) => {
        const capture = new FakeCapture(stream, onFrame);
        captures.push(capture);
        return capture;
      },
      visibility: visibility.visibility,
    });
    await session.start();
    streams[0]!.tracks[0]!.unplug();
    expect(session.getState().state).toBe("error");
    expect(session.getState().error?.code).toBe("device-unplugged");
    devices.fireDeviceChange();
    await until(() => session.getState().state === "listening");
    expect(devices.calls).toHaveLength(2);
    expect(captures).toHaveLength(2);
    expect(streams[1]!.tracks[0]!.readyState).toBe("live");

    session.pressPushToTalk();
    await sleep(30);
    visibility.setHidden(true);
    expect(session.getState().state).toBe("error");
    expect(session.getState().error?.code).toBe("page-suspended");
    expect(captures[1]!.paused).toBe(1);
    visibility.setHidden(false);
    await until(() => session.getState().state === "listening");
    expect(captures[1]!.resumed).toBe(1);
    await session.close();
  });

  test("cleans up tracks, capture, listeners, timers, and transcriber on close", async () => {
    const transcriber = new FakeTranscriber();
    const { session, captures, devices, visibility } = harness({ transcriber });
    const turns: string[] = [];
    session.on("turn", (event) => turns.push(event.text));
    await session.start();
    const track = (captures[0]!.stream as unknown as FakeStream).tracks[0]!;
    session.pressPushToTalk();
    await sleep(30);
    captures[0]!.emit(frame(0.2));
    session.releasePushToTalk();
    await session.close();
    await sleep(60);

    expect(track.stopCalls).toBe(1);
    expect(captures[0]!.stopped).toBe(1);
    expect(visibility.listenerCount()).toBe(0);
    expect(devices.listeners.get("devicechange")?.size ?? 0).toBe(0);
    expect(track.listenerCount("ended")).toBe(0);
    expect(transcriber.closeCalls).toBe(1);
    expect(transcriber.fullCalls).toHaveLength(0);
    expect(turns).toEqual([]);
    expect(session.getState().state).toBe("idle");
    await expect(session.start()).rejects.toMatchObject({ code: "closed" });
    await session.close();
    expect(transcriber.closeCalls).toBe(1);
  });
});
