import { expect, test } from "@playwright/test";
import { gotoHarness } from "./helpers";

type AnySdk = Record<string, any>;

interface ModelAvailability {
  cactusWhistle: boolean;
  moonshineTiny: boolean;
  moonshineSmall: boolean;
  parakeetV3: boolean;
}

async function runLocalSession(
  page: import("@playwright/test").Page,
  modelId: string,
  options: Record<string, unknown> = {},
): Promise<{
  text: string;
  finals: number;
  progress: Array<{ fraction?: number; filesLoaded: number; filesTotal: number }>;
}> {
  return await page.evaluate(
    async ({ modelId, options }) => {
      const sdk = window.sdk as unknown as AnySdk;
      const response = await fetch("/speech.wav");
      const wav = await response.arrayBuffer();
      const view = new DataView(wav);
      let offset = 12;
      let sampleRate = 0;
      let channels = 0;
      let bits = 0;
      let dataOffset = 0;
      let dataLength = 0;
      while (offset + 8 <= view.byteLength) {
        const id = String.fromCharCode(
          view.getUint8(offset),
          view.getUint8(offset + 1),
          view.getUint8(offset + 2),
          view.getUint8(offset + 3),
        );
        const size = view.getUint32(offset + 4, true);
        if (id === "fmt ") {
          channels = view.getUint16(offset + 10, true);
          sampleRate = view.getUint32(offset + 12, true);
          bits = view.getUint16(offset + 22, true);
        }
        if (id === "data") {
          dataOffset = offset + 8;
          dataLength = size;
          break;
        }
        offset += 8 + size + (size % 2);
      }
      if (channels !== 1 || sampleRate !== 16_000 || bits !== 16) {
        throw new Error(`unexpected speech fixture format ${channels}/${sampleRate}/${bits}`);
      }
      const pcm = new Float32Array(dataLength / 2);
      for (let index = 0; index < pcm.length; index++) {
        pcm[index] = view.getInt16(dataOffset + index * 2, true) / 32_768;
      }
      const cacheName = `sap-${modelId}-test-cache`;
      const progress: Array<{ fraction?: number; filesLoaded: number; filesTotal: number }> = [];
      const assets = sdk.createProxyAssetResolver(window.location.origin, modelId, { cacheName });
      const session = new sdk.LocalTranscriptionSession({
        modelId,
        language: "en",
        assets,
        options,
        onDownloadProgress: (entry: {
          fraction?: number;
          filesLoaded: number;
          filesTotal: number;
        }) => {
          progress.push({
            fraction: entry.fraction,
            filesLoaded: entry.filesLoaded,
            filesTotal: entry.filesTotal,
          });
        },
      });
      const updates: Array<{ text: string; startMs: number; endMs: number; final?: boolean }> = [];
      session.subscribe((update: (typeof updates)[number]) => updates.push(update));
      await session.transcribeFrames(
        (async function* () {
          for (let start = 0; start < pcm.length; start += 1_600) {
            const samples = pcm.slice(start, Math.min(pcm.length, start + 1_600));
            yield {
              samples,
              sampleRate: 16_000 as const,
              startMs: Math.round(start / 16),
              endMs: Math.round((start + samples.length) / 16),
              streamId: 0,
              channelIndex: 0,
            };
          }
        })(),
      );
      session.setCommittedMs(60_000);
      await new Promise((resolve) => setTimeout(resolve, 0));
      await session.close();
      return {
        text: updates.map((update) => update.text).join(" "),
        finals: updates.filter((update) => update.final === true).length,
        progress,
      };
    },
    { modelId, options },
  );
}

test.describe("on-device transcription (browser)", () => {
  test("runs real Cactus Whistle inference through the model proxy with progress and cache", async ({
    page,
    request,
  }) => {
    const availability = (await request.get("/__model-available").then((response) =>
      response.json(),
    )) as ModelAvailability;
    test.skip(
      !availability.cactusWhistle,
      "set SAP_WHISTLE_MODEL_PATH to a pinned whistle.cact to run real inference",
    );
    test.setTimeout(120_000);
    await gotoHarness(page);
    const result = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const response = await fetch("/speech.wav");
      const wav = await response.arrayBuffer();
      const view = new DataView(wav);
      let offset = 12;
      let sampleRate = 0;
      let channels = 0;
      let bits = 0;
      let dataOffset = 0;
      let dataLength = 0;
      while (offset + 8 <= view.byteLength) {
        const id = String.fromCharCode(
          view.getUint8(offset),
          view.getUint8(offset + 1),
          view.getUint8(offset + 2),
          view.getUint8(offset + 3),
        );
        const size = view.getUint32(offset + 4, true);
        if (id === "fmt ") {
          channels = view.getUint16(offset + 10, true);
          sampleRate = view.getUint32(offset + 12, true);
          bits = view.getUint16(offset + 22, true);
        }
        if (id === "data") {
          dataOffset = offset + 8;
          dataLength = size;
          break;
        }
        offset += 8 + size + (size % 2);
      }
      if (channels !== 1 || sampleRate !== 16_000 || bits !== 16) {
        throw new Error(`unexpected speech fixture format ${channels}/${sampleRate}/${bits}`);
      }
      const pcm = new Float32Array(dataLength / 2);
      for (let index = 0; index < pcm.length; index++) {
        pcm[index] = view.getInt16(dataOffset + index * 2, true) / 32_768;
      }
      const progress: Array<{ fraction?: number; filesLoaded: number; filesTotal: number }> = [];
      const assets = sdk.createProxyAssetResolver(window.location.origin, "cactus-whistle", {
        cacheName: "sap-whistle-test-cache",
      });
      const session = new sdk.LocalTranscriptionSession({
        modelId: "cactus-whistle",
        language: "en",
        assets,
        onDownloadProgress: (entry: {
          fraction?: number;
          filesLoaded: number;
          filesTotal: number;
        }) => {
          progress.push({
            fraction: entry.fraction,
            filesLoaded: entry.filesLoaded,
            filesTotal: entry.filesTotal,
          });
        },
      });
      const updates: Array<{ text: string; startMs: number; endMs: number; final?: boolean }> = [];
      session.subscribe((update: (typeof updates)[number]) => updates.push(update));
      await session.transcribeFrames(
        (async function* () {
          for (let start = 0; start < pcm.length; start += 1_600) {
            const samples = pcm.slice(start, Math.min(pcm.length, start + 1_600));
            yield {
              samples,
              sampleRate: 16_000 as const,
              startMs: Math.round(start / 16),
              endMs: Math.round((start + samples.length) / 16),
              streamId: 0,
              channelIndex: 0,
            };
          }
        })(),
      );
      session.setCommittedMs(60_000);
      await new Promise((resolve) => setTimeout(resolve, 0));
      await session.close();
      const cache = await caches.open("sap-whistle-test-cache");
      const cacheKeys = (await cache.keys()).map((entry) => entry.url);
      return {
        text: updates.map((update) => update.text).join(" "),
        finals: updates.filter((update) => update.final === true).length,
        progress,
        cacheKeys,
      };
    });
    expect(result.text.toLowerCase()).toMatch(/hello|world|this|test/);
    expect(result.finals).toBeGreaterThan(0);
    expect(result.progress.at(-1)).toMatchObject({ filesLoaded: 1, filesTotal: 1, fraction: 1 });
    expect(result.cacheKeys.some((url) => url.includes("/v1/models/cactus-whistle/files/whistle.cact"))).toBe(
      true,
    );
  });


  for (const { modelId, name, env, availabilityKey } of [
    {
      modelId: "moonshine-tiny",
      name: "Tiny",
      env: "SAP_MOONSHINE_TINY_DIR",
      availabilityKey: "moonshineTiny" as const,
    },
    {
      modelId: "moonshine-small",
      name: "Small",
      env: "SAP_MOONSHINE_SMALL_DIR",
      availabilityKey: "moonshineSmall" as const,
    },
  ]) {
    test(`runs real Moonshine ${name} inference with pinned weights`, async ({
      page,
      request,
    }) => {
      const availability = (await request.get("/__model-available").then((response) =>
        response.json(),
      )) as ModelAvailability;
      test.skip(
        !availability[availabilityKey],
        `set ${env} to the pinned Moonshine streaming files to run real inference`,
      );
      test.setTimeout(240_000);
      await gotoHarness(page);
      const result = await runLocalSession(page, modelId);
      expect(result.text.toLowerCase()).toMatch(
        /hello|world|this|test|speech|sentence|audio|listen/,
      );
      expect(result.finals).toBeGreaterThan(0);
    });
  }

  test("runs real Parakeet inference with pinned weights", async ({ page, request }) => {
    const availability = (await request.get("/__model-available").then((response) =>
      response.json(),
    )) as ModelAvailability;
    test.skip(
      !availability.parakeetV3,
      "set SAP_PARAKEET_DIR to the pinned Parakeet v3 files to run real inference",
    );
    test.setTimeout(300_000);
    await gotoHarness(page);
    const result = await runLocalSession(page, "parakeet-v3", {
      backend: "wasm",
      wasmPaths: "/node_modules/onnxruntime-web/dist/",
    });
    expect(result.text.toLowerCase()).toMatch(/hello|world|this|test|speech|sentence|audio|listen/);
    expect(result.finals).toBeGreaterThan(0);
  });

  test("falls back to server live transcription when a real loader fails", async ({ page }) => {
    await gotoHarness(page);
    await page.evaluate(() => window.__harness.patchGetUserMedia());
    const result = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const client = new sdk.RecordingsClient(
        new sdk.SdkTransport({ baseUrl: window.location.origin }),
      );
      const failingAssets = {
        async url(path: string) {
          return `${window.location.origin}/missing/${path}`;
        },
        async bytes(path: string) {
          throw new Error(`model download failed for ${path}`);
        },
      };
      const controller = await client.startLive({
        title: "on-device-fallback",
        timesliceMs: 100,
        localTranscription: {
          modelId: "cactus-whistle",
          language: "en",
          assets: failingAssets,
        },
      });
      const recordingId = controller.recordingId;
      const deadline = Date.now() + 8_000;
      while (controller.getState().localTranscription !== "fallback") {
        if (Date.now() > deadline) {
          throw new Error(`fallback timed out: ${JSON.stringify(controller.getState())}`);
        }
        await new Promise((resolve) => setTimeout(resolve, 40));
      }
      await controller.stop();
      const events = await fetch(`/v1/recordings/${recordingId}/events`).then((response) =>
        response.json(),
      );
      return {
        localMode: controller.getState().localTranscription,
        fallbackEvents: events.events.filter(
          (event: { type: string }) => event.type === "transcription_source",
        ).length,
      };
    });
    expect(result.localMode).toBe("fallback");
    expect(result.fallbackEvents).toBeGreaterThan(0);
  });
});
