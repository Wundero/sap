import { expect, test } from "@playwright/test";
import { createHash, randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { gotoHarness } from "./helpers";

type AnySdk = Record<string, any>;

const fixtureRoot = new URL("./fixtures/tts-model/", import.meta.url);
const ttsFiles = [
  "config.json",
  "tokenizer.json",
  "default-voice.safetensors",
  "model.q8.gguf",
].map((name) => {
  const bytes = readFileSync(new URL(name, fixtureRoot));
  return {
    name,
    url: `https://models.example/phonon/${name}`,
    sha256: createHash("sha256").update(bytes).digest("hex"),
    sizeBytes: bytes.length,
    mediaType: name.endsWith(".json") ? "application/json" : "application/octet-stream",
  };
});

const fixtureCatalog: Array<Record<string, unknown>> = [
  {
    id: "phonon-31m",
    name: "Phonon fixture",
    version: "fixture@v1",
    languages: ["en"],
    license: "Apache-2.0",
    attribution: "Fixture attribution",
    provisional: true,
    defaultVoice: "default",
    voices: [
      {
        id: "default",
        name: "Default voice (provisional)",
        language: "en",
        file: "default-voice.safetensors",
        license: "Apache-2.0",
        attribution: "Fixture voice attribution",
        provisional: true,
      },
    ],
    files: ttsFiles,
  },
];

test.describe("local speech (browser)", () => {
  test("prefetches pinned phonon assets into Cache Storage and loads offline", async ({ page }) => {
    test.setTimeout(60_000);
    const mirrorRequests: string[] = [];
    page.on("request", (request) => {
      if (request.url().includes("/tts-mirror/")) mirrorRequests.push(request.url());
    });
    await gotoHarness(page);
    const cacheName = `tts-cache-${randomUUID().slice(0, 8)}`;
    const result = await page.evaluate(
      async ({ catalog, cacheName }) => {
        const sdk = window.sdk as unknown as AnySdk;
        const capture = { disposed: 0, streamed: [] as string[] };
        const fakeRuntime = {
          PhononTTS: {
            async load() {
              return {
                sampleRate: 24_000,
                voices: ["default"],
                languages: ["en"],
                stream(text: string) {
                  capture.streamed.push(text);
                  return (async function* () {
                    yield new Float32Array([0.1, -0.1, 0.2]);
                  })();
                },
                dispose() {
                  capture.disposed += 1;
                },
              };
            },
          },
        };
        const baseMirror = `${window.location.origin}/tts-mirror`;
        const resolver = sdk.createDirectAssetResolver("phonon-31m", {
          catalog,
          baseUrl: baseMirror,
          cacheName,
        });
        const registry = new sdk.SpeechRegistry();
        const progress: Array<{ fraction?: number; filesLoaded: number; filesTotal: number }> = [];
        await registry.prefetchVoices({
          language: "en",
          assets: resolver,
          loadOptions: { catalog, runtime: fakeRuntime },
          onDownloadProgress: (entry: {
            fraction?: number;
            filesLoaded: number;
            filesTotal: number;
          }) => progress.push(entry),
        });
        Object.defineProperty(navigator, "onLine", { configurable: true, value: false });
        const offlineResolver = sdk.createDirectAssetResolver("phonon-31m", {
          catalog,
          baseUrl: baseMirror,
          cacheName,
          fetch: async () => {
            throw new Error("offline network used");
          },
        });
        await registry.prefetchVoices({
          language: "en",
          assets: offlineResolver,
          loadOptions: { catalog, runtime: fakeRuntime },
        });
        const synth = await registry.load({
          language: "en",
          assets: offlineResolver,
          loadOptions: { catalog, runtime: fakeRuntime },
        });
        const chunks: Array<{ text?: string; length: number; sampleRate: number }> = [];
        for await (const chunk of synth.stream("Offline speech. Second sentence.")) {
          chunks.push({
            text: chunk.text,
            length: chunk.audio.length,
            sampleRate: chunk.sampleRate,
          });
        }
        await registry.close();
        return {
          progress: progress.at(-1),
          chunks,
          streamed: capture.streamed,
          disposed: capture.disposed,
        };
      },
      { catalog: fixtureCatalog, cacheName },
    );
    expect(mirrorRequests).toHaveLength(4);
    expect(result.progress).toMatchObject({ filesLoaded: 4, filesTotal: 4, fraction: 1 });
    expect(result.streamed).toEqual(["Offline speech.", "Second sentence."]);
    expect(result.chunks).toEqual([
      { text: "Offline speech.", length: 3, sampleRate: 24_000 },
      { text: "Second sentence.", length: 3, sampleRate: 24_000 },
    ]);
    expect(result.disposed).toBe(1);
  });

  test("gapless player schedules real Web Audio chunks and stops immediately", async ({
    page,
  }) => {
    await gotoHarness(page);
    const result = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const context = new AudioContext();
      const player = new sdk.SpeechPlayer({ audioContext: context });
      const synth = {
        languages: ["en"],
        voices: [],
        sampleRate: 24_000,
        async *stream() {
          for (let index = 0; index < 40; index++) {
            yield {
              audio: new Float32Array(2_400).fill(0.05),
              sampleRate: 24_000,
              text: `Chunk ${index}.`,
            };
          }
        },
        async close() {},
      };
      const playPromise = player.play(synth, "chunks");
      await new Promise((resolve) => setTimeout(resolve, 30));
      const before = player.getState();
      const started = performance.now();
      const stopped = player.stop();
      const stopLatencyMs = performance.now() - started;
      const after = player.getState();
      const resolved = await playPromise;
      await context.close().catch(() => undefined);
      return {
        beforeState: before.state,
        beforeQueued: before.queuedSources,
        stoppedState: stopped.state,
        resolvedState: resolved.state,
        afterQueued: after.queuedSources,
        stopLatencyMs,
      };
    });
    expect(result.beforeQueued).toBeGreaterThan(0);
    expect(result.beforeState).toBe("playing");
    expect(result.stoppedState).toBe("stopped");
    expect(result.afterQueued).toBe(0);
    expect(result.resolvedState).toBe("stopped");
    expect(result.stopLatencyMs).toBeLessThan(25);
  });
});
