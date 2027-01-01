import { expect, test } from "@playwright/test";
import { gotoHarness } from "./helpers";

type AnySdk = Record<string, any>;

test.describe("voice push-to-talk (browser)", () => {
  test("runs sap-server PTT against the mock server with real microphone capture", async ({
    page,
  }) => {
    await gotoHarness(page);
    const result = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const title = `voice-ptt-${Math.random().toString(36).slice(2, 10)}`;
      const captured: Record<string, any> = {};
      Object.defineProperty(navigator.mediaDevices, "getUserMedia", {
        configurable: true,
        writable: true,
        value: async (constraints: MediaStreamConstraints) => {
          captured.constraints = constraints;
          const stream = await window.__harness.createFakeAudioStream();
          captured.track = stream.getAudioTracks()[0];
          return stream;
        },
      });
      const client = new sdk.RecordingsClient(
        new sdk.SdkTransport({ baseUrl: window.location.origin }),
      );
      const transcriber = sdk.createServerVoiceTranscriber(client, {
        title,
        pollIntervalMs: 20,
      });
      const session = sdk.createVoiceSession({
        transcriber,
        preRollMs: 150,
        releaseTailMs: 120,
        minPressMs: 100,
      });
      const states: string[] = [];
      const transcripts: string[] = [];
      const turns: string[] = [];
      const errors: string[] = [];
      session.on("state-change", (event: any) => states.push(event.state));
      session.on("transcript", (event: any) => transcripts.push(event.text));
      session.on("turn", (event: any) => turns.push(event.text));
      session.on("error", (error: any) => errors.push(error.code));

      await session.start();
      await new Promise((resolve) => setTimeout(resolve, 180));
      const before = await client.list();
      const beforeCount = before.items.filter((item: any) => item.title === title).length;

      session.pressPushToTalk();
      await new Promise((resolve) => setTimeout(resolve, 250));
      session.releasePushToTalk();

      const deadline = Date.now() + 10_000;
      let recordingId: string | null = null;
      while (Date.now() < deadline) {
        const list = await client.list();
        const item = list.items.find(
          (entry: any) => entry.title === title && entry.status === "processing",
        );
        if (item !== undefined) {
          recordingId = item.id;
          break;
        }
        await new Promise((resolve) => setTimeout(resolve, 30));
      }
      if (recordingId === null) throw new Error("PTT upload was not finalized");
      const serverRecording = await fetch(`/__recordings/${recordingId}`).then((response) =>
        response.json(),
      );
      await fetch(`/__recordings/${recordingId}/transcript`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ status: "final", text: "server browser transcript" }),
      });
      const turnDeadline = Date.now() + 10_000;
      while (turns.length === 0 && Date.now() < turnDeadline) {
        await new Promise((resolve) => setTimeout(resolve, 25));
      }
      const deletedStatus = await fetch(`/v1/recordings/${recordingId}`).then(
        (response) => response.status,
      );
      const stateBeforeClose = session.getState().state;
      await session.close();
      return {
        constraints: captured.constraints,
        trackState: captured.track.readyState,
        beforeCount,
        uploadedBytes: serverRecording.bytes,
        transcripts,
        turns,
        states,
        errors,
        deletedStatus,
        stateBeforeClose,
      };
    });
    expect(result.constraints).toEqual({
      video: false,
      audio: {
        echoCancellation: true,
        noiseSuppression: true,
        autoGainControl: true,
      },
    });
    expect(result.beforeCount).toBe(0);
    expect(result.uploadedBytes).toBeGreaterThan(44);
    expect(result.transcripts).toContain("server browser transcript");
    expect(result.turns).toEqual(["server browser transcript"]);
    expect(result.errors).toEqual([]);
    expect(result.states).toContain("listening");
    expect(result.states).toContain("user-speaking");
    expect(result.states).toContain("thinking");
    expect(result.stateBeforeClose).toBe("listening");
    expect(result.deletedStatus).toBe(404);
    expect(result.trackState).toBe("ended");
  });

  test("runs local-adapter PTT with live partials then the full pass", async ({ page }) => {
    await gotoHarness(page);
    const result = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const localSdk = (window as unknown as { localSdk: AnySdk }).localSdk;
      Object.defineProperty(navigator.mediaDevices, "getUserMedia", {
        configurable: true,
        writable: true,
        value: async () => window.__harness.createFakeAudioStream(),
      });
      const local = {
        modelId: "fake-local",
        language: "en",
        async transcribe(audio: Float32Array | { samples: Float32Array }) {
          const samples = audio instanceof Float32Array ? audio : audio.samples;
          return { text: `local ${samples.length}`, words: [], updates: [] };
        },
        async *transcribeStream(frames: AsyncIterable<any>) {
          let count = 0;
          for await (const frame of frames) {
            count += 1;
            yield {
              text: `live ${count}`,
              startMs: frame.startMs,
              endMs: frame.endMs,
            };
          }
        },
        getAudio() {
          return undefined;
        },
        async close() {},
      };
      const transcriber = localSdk.createLocalVoiceTranscriber(local);
      const session = sdk.createVoiceSession({
        transcriber,
        preRollMs: 120,
        releaseTailMs: 100,
        minPressMs: 80,
      });
      const transcripts: string[] = [];
      const turns: string[] = [];
      session.on("transcript", (event: any) => transcripts.push(event.text));
      session.on("turn", (event: any) => turns.push(event.text));
      await session.start();
      session.pressPushToTalk();
      await new Promise((resolve) => setTimeout(resolve, 180));
      const partialBeforeRelease = transcripts.some((text) => text.startsWith("live "));
      session.releasePushToTalk();
      const deadline = Date.now() + 5000;
      while (turns.length === 0 && Date.now() < deadline) {
        await new Promise((resolve) => setTimeout(resolve, 25));
      }
      await session.close();
      return { partialBeforeRelease, transcripts, turns };
    });
    expect(result.partialBeforeRelease).toBe(true);
    expect(result.turns).toHaveLength(1);
    expect(result.turns[0]).toMatch(/^local \d+$/);
    expect(Number(result.turns[0]?.split(" ")[1])).toBeGreaterThan(0);
  });

  test("runs the React voice hooks for always-on wake, turns, metrics, mode switches, and cleanup", async ({
    page,
  }) => {
    await page.goto("/react.html");
    await page.waitForFunction(() => (window as any).__voiceHook !== undefined);
    const result = await page.evaluate(async () => {
      const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
      const until = async (predicate: () => boolean, timeoutMs = 5000, label = "") => {
        const deadline = Date.now() + timeoutMs;
        while (!predicate()) {
          if (Date.now() > deadline) throw new Error(`condition timed out: ${label}`);
          await wait(10);
        }
      };
      let getUserMediaCalls = 0;
      const track = {
        kind: "audio",
        readyState: "live",
        stopCalls: 0,
        addEventListener() {},
        removeEventListener() {},
        stop() {
          this.stopCalls += 1;
          this.readyState = "ended";
        },
      };
      const stream = {
        getAudioTracks: () => [track],
        getTracks: () => [track],
      };
      Object.defineProperty(navigator.mediaDevices, "getUserMedia", {
        configurable: true,
        writable: true,
        value: async () => {
          getUserMediaCalls += 1;
          return stream as unknown as MediaStream;
        },
      });
      const target = window as any;
      const hook = target.__voiceHook;
      await hook.start();
      const states: string[] = [];
      const offStates = hook.session.on("state-change", (event: any) =>
        states.push(event.state),
      );
      hook.setMode("conversation");
      hook.setMode("always-on");
      target.__emitVoice(0.2, 100);
      target.__emitVoice(0.2, 100);
      target.__emitVoice(0, 100);
      target.__emitVoice(0, 100);
      await until(() => target.__voiceHook.wake.awake === true, 5000, "awake");
      target.__emitVoice(0.2, 100);
      target.__emitVoice(0.2, 100);
      target.__emitVoice(0, 100);
      target.__emitVoice(0, 100);
      await until(() => target.__voiceHook.turns.length === 1, 5000, "turn");
      const turnText = target.__voiceHook.turns[0]?.text;
      const transcriptText = target.__voiceHook.transcript?.text;
      const metricsAfterTurn = target.__voiceHook.session.getMetrics();
      const listenerCountAfterTurn = metricsAfterTurn.listenerCount;
      await until(() => target.__voiceHook.wake.waiting === true, 5000, "quiet timeout");
      const wakeWaiting = target.__voiceHook.wake.waiting;
      const session = hook.session;
      const metricsAfterQuiet = session.getMetrics();
      offStates();
      target.__unmountVoice();
      await wait(50);
      const metricsAfterUnmount = session.getMetrics();
      return {
        getUserMediaCalls,
        turnText,
        transcriptText,
        states,
        wakeWaiting,
        listenerCountAfterTurn,
        wakeAttempts: metricsAfterTurn.wakeAttempts,
        wakeDetections: metricsAfterTurn.wakeDetections,
        turnCount: metricsAfterTurn.turnCount,
        pendingTimers: metricsAfterQuiet.pendingTimers,
        trackStopCalls: track.stopCalls,
        transcriberCloses: Number(target.__voiceTranscriberCloses ?? 0),
        listenerCountAfterUnmount: metricsAfterUnmount.listenerCount,
        microphoneActiveAfterUnmount: metricsAfterUnmount.microphoneActive,
      };
    });
    expect(result.getUserMediaCalls).toBe(1);
    expect(result.turnText).toBe("hook voice turn");
    expect(result.transcriptText).toBe("hook voice turn");
    expect(result.wakeWaiting).toBe(true);
    expect(result.wakeAttempts).toBeGreaterThanOrEqual(1);
    expect(result.wakeDetections).toBe(1);
    expect(result.turnCount).toBe(1);
    expect(result.pendingTimers).toBe(0);
    expect(result.listenerCountAfterTurn).toBeGreaterThan(0);
    expect(result.trackStopCalls).toBeGreaterThanOrEqual(1);
    expect(result.transcriberCloses).toBe(1);
    expect(result.listenerCountAfterUnmount).toBe(0);
    expect(result.microphoneActiveAfterUnmount).toBe(false);
    expect(result.states).toContain("listening");
  });

  test("runs conversation turns, real Web Audio playback, and barge-in interruption", async ({
    page,
  }) => {
    await gotoHarness(page);
    const result = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      Object.defineProperty(navigator.mediaDevices, "getUserMedia", {
        configurable: true,
        writable: true,
        value: async () => window.__harness.createFakeAudioStream(),
      });
      const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
      const until = async (predicate: () => boolean, timeoutMs = 5000, label = "") => {
        const deadline = Date.now() + timeoutMs;
        while (!predicate()) {
          if (Date.now() > deadline) throw new Error(`condition timed out: ${label}`);
          await wait(10);
        }
      };
      let onFrame: ((frame: any) => void) | null = null;
      const capture = {
        async start() {},
        async stop() {},
        emit(samples: Float32Array) {
          onFrame?.({
            samples,
            sampleRate: 16_000,
            startMs: 0,
            endMs: Math.round((samples.length / 16_000) * 1000),
            streamId: 0,
            channelIndex: 0,
          });
        },
      };
      const frame = (ms: number, value: number) =>
        new Float32Array(Math.round(ms * 16)).fill(value);
      let fullCall = 0;
      const transcriber = {
        supportsStreaming: true,
        supportsEndOfTurn: false,
        async *transcribeStream(frames: AsyncIterable<any>) {
          for await (const _frame of frames) {
            yield { text: "stop please", final: false };
          }
        },
        async transcribe() {
          fullCall += 1;
          return { text: fullCall === 1 ? "first question" : "stop please" };
        },
        async close() {},
      };
      const localSdk = (window as unknown as { localSdk: AnySdk }).localSdk;
      const speaker = {
        languages: ["en"],
        voices: [{ id: "default", name: "Default", language: "en", license: "MIT" }],
        sampleRate: 8_000,
        async *stream(text: string | AsyncIterable<string>, options: any) {
          let index = 0;
          for await (const sentence of localSdk.streamSpeechSentences(text, {
            signal: options?.signal,
          })) {
            if (options?.signal?.aborted) throw new Error("aborted");
            yield {
              audio: new Float32Array(8_000 * 0.3).fill(0.2),
              sampleRate: 8_000,
              text: sentence,
              textId: String(index++),
            };
          }
        },
        async close() {},
      };
      const originalPause = sdk.SpeechPlayer.prototype.pause;
      let pauseAt = 0;
      sdk.SpeechPlayer.prototype.pause = function (this: any) {
        pauseAt = performance.now();
        return originalPause.call(this);
      };
      const session = sdk.createVoiceSession({
        mode: "conversation",
        transcriber,
        speaker,
        mediaDevices: navigator.mediaDevices,
        createCapture: (_stream: MediaStream, frameHandler: (frame: any) => void) => {
          onFrame = frameHandler;
          return capture;
        },
      });
      const states: string[] = [];
      const turns: string[] = [];
      const interrupted: any[] = [];
      let replySignalAborted = false;
      let firstTurn = true;
      session.on("state-change", (event: any) => states.push(`${event.previous}->${event.state}`));
      session.on("interrupted", (event: any) => interrupted.push(event));
      session.on("turn", ({ text, signal }: any) => {
        turns.push(text);
        if (!firstTurn) return;
        firstTurn = false;
        void (async () => {
          await session.speak((async function* () {
            yield "First sentence. Second sentence.";
            await new Promise<void>((resolve) => {
              const abort = () => {
                replySignalAborted = true;
                resolve();
              };
              if (signal.aborted) abort();
              else signal.addEventListener("abort", abort, { once: true });
            });
          })());
        })();
      });
      await session.start();
      capture.emit(frame(100, 0.2));
      capture.emit(frame(100, 0.2));
      for (let index = 0; index < 8; index++) capture.emit(frame(100, 0));
      await until(() => turns.length === 1, 5000, "first turn");
      await until(() => session.getState().state === "agent-speaking", 5000, "agent-speaking");
      await until(() => session.getState().heardText.includes("First sentence."), 5000, "heard first");
      const emitAt = performance.now();
      capture.emit(frame(100, 0.3));
      const pauseLatencyMs = (pauseAt || performance.now()) - emitAt;
      await wait(10);
      capture.emit(frame(100, 0.3));
      await wait(10);
      capture.emit(frame(100, 0.3));
      await until(() => interrupted.length === 1, 5000, "interrupted");
      for (let index = 0; index < 8; index++) capture.emit(frame(100, 0));
      await until(() => turns.length === 2, 5000, "second turn");
      await until(() => session.getState().state === "listening", 5000, "listening");
      const stateBeforeClose = session.getState().state;
      await session.close();
      sdk.SpeechPlayer.prototype.pause = originalPause;
      return {
        pauseLatencyMs,
        states,
        turns,
        interrupted,
        replySignalAborted,
        stateBeforeClose,
      };
    });
    expect(result.pauseLatencyMs).toBeGreaterThanOrEqual(0);
    expect(result.pauseLatencyMs).toBeLessThan(50);
    expect(result.turns).toEqual(["first question", "stop please"]);
    expect(result.interrupted).toHaveLength(1);
    expect(result.interrupted[0]).toMatchObject({ reason: "barge-in" });
    expect(result.interrupted[0]?.heardText).toContain("First sentence.");
    expect(result.interrupted[0]?.spokenText).toContain("Second sentence.");
    expect(result.replySignalAborted).toBe(true);
    expect(result.states).toContain("agent-speaking->user-speaking");
    expect(result.stateBeforeClose).toBe("listening");
  });
});
