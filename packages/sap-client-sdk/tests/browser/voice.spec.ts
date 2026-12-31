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
});
