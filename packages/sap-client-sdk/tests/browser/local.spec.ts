import { expect, test } from "@playwright/test";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { gotoHarness } from "./helpers";

type AnyLocalSdk = Record<string, any>;

const fixtureBytes = (name: string): Uint8Array =>
  new Uint8Array(readFileSync(new URL(`./fixtures/tinyasr/${name}`, import.meta.url)));

const fixtureCatalog = (() => {
  const makeFile = (name: string) => {
    const bytes = fixtureBytes(name);
    return {
      name,
      url: `https://tinyasr.test/tinyasr/${name}`,
      sha256: createHash("sha256").update(bytes).digest("hex"),
      sizeBytes: bytes.length,
      mediaType: "application/octet-stream",
    };
  };
  return [
    {
      id: "tinyasr",
      name: "tinyasr",
      version: "test@v1",
      languages: ["en"],
      license: "Apache-2.0",
      attribution: "test",
      files: [makeFile("silero_vad.onnx"), makeFile("en-ru-uk.tzf")],
    },
  ];
})();

test.describe("client-only local transcription (browser)", () => {
  test("prefetches, reuses cache offline, makes no server requests, stays responsive, and cleans up", async ({
    page,
  }) => {
    test.setTimeout(60_000);
    await gotoHarness(page);
    const serverRequests: string[] = [];
    page.on("request", (request) => {
      const url = request.url();
      if (url.includes("/v1/") || url.includes("/recordings")) serverRequests.push(url);
    });
    const cacheName = `local-browser-${Math.random().toString(36).slice(2, 10)}`;
    const result = await page.evaluate(
      async ({ catalog, cacheName }) => {
        const sdk = window.localSdk as unknown as AnyLocalSdk;
        let mirrorFetches = 0;
        const countingFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
          mirrorFetches += 1;
          return fetch(input, init);
        }) as typeof fetch;
        const progress: Array<{ filesLoaded: number; filesTotal: number; fraction?: number }> = [];
        const prefetched = await sdk.prefetchModels(
          {
            language: "en",
            onProgress: (entry: {
              filesLoaded: number;
              filesTotal: number;
              fraction?: number;
            }) => progress.push({
              filesLoaded: entry.filesLoaded,
              filesTotal: entry.filesTotal,
              ...(entry.fraction === undefined ? {} : { fraction: entry.fraction }),
            }),
          },
          {
            direct: { catalog, baseUrl: "/tinyasr-mirror", fetch: countingFetch },
            cacheName,
            validateChecksums: false,
          },
        );

        Object.defineProperty(navigator, "onLine", { configurable: true, value: false });
        let networkAttempts = 0;
        const failingFetch = (async () => {
          networkAttempts += 1;
          throw new Error("offline network must not be used after prefetch");
        }) as unknown as typeof fetch;

        const calls = {
          loadModels: 0,
          createFile: 0,
          fileFinish: 0,
          freeFile: 0,
          freeModel: 0,
          close: 0,
        };
        const backend = {
          async loadModels() {
            calls.loadModels += 1;
            return { model: 21, languages: ["en"] };
          },
          async freeModel() {
            calls.freeModel += 1;
          },
          async loadLid() {
            return 22;
          },
          async detectLanguage() {
            return null;
          },
          async freeLid() {},
          async createSession() {
            return 23;
          },
          async sessionPush() {
            return [];
          },
          async sessionFinish() {
            return [];
          },
          async freeSession() {},
          async createFile() {
            calls.createFile += 1;
            await new Promise((resolve) => setTimeout(resolve, 50));
            return 24;
          },
          async filePush() {
            await new Promise((resolve) => setTimeout(resolve, 50));
            return [];
          },
          async fileFinish() {
            calls.fileFinish += 1;
            await new Promise((resolve) => setTimeout(resolve, 50));
            return [[{ text: "offline", start: 0, end: 0.2 }]];
          },
          async freeFile() {
            calls.freeFile += 1;
          },
          async close() {
            calls.close += 1;
          },
        };
        const transcriber = await sdk.createLocalTranscriber({
          language: "en",
          direct: { catalog, baseUrl: "/tinyasr-mirror", fetch: failingFetch },
          cacheName,
          validateChecksums: false,
          tinyAsrBackend: backend,
        });
        let ticks = 0;
        const timer = setInterval(() => {
          ticks += 1;
        }, 10);
        const output = await transcriber.transcribe(new Float32Array(3_200));
        clearInterval(timer);
        await transcriber.close();
        let closedError = "";
        try {
          await transcriber.transcribe(new Float32Array(1_600));
        } catch (error) {
          closedError = error instanceof Error ? error.message : String(error);
        }
        return {
          prefetched,
          progress,
          mirrorFetches,
          networkAttempts,
          calls,
          text: output.text,
          words: output.words.map((word: { text: string; startMs: number; endMs: number }) => [
            word.text,
            word.startMs,
            word.endMs,
          ]),
          ticks,
          closedError,
        };
      },
      { catalog: fixtureCatalog, cacheName },
    );

    expect(result.prefetched[0]).toMatchObject({
      modelId: "tinyasr",
      language: "en",
      files: ["silero_vad.onnx", "en-ru-uk.tzf"],
    });
    expect(result.progress.at(-1)).toMatchObject({ filesLoaded: 2, filesTotal: 2 });
    expect(result.mirrorFetches).toBe(2);
    expect(result.networkAttempts).toBe(0);
    expect(result.text).toBe("offline");
    expect(result.words).toEqual([["offline", 0, 200]]);
    expect(result.ticks).toBeGreaterThan(0);
    expect(result.calls).toMatchObject({ loadModels: 1, fileFinish: 1, freeFile: 1, freeModel: 1 });
    expect(result.closedError).toContain("closed");
    expect(serverRequests).toEqual([]);
  });

  test("loads the shipped tinyasr WebAssembly in a Worker and reports invalid model bytes", async ({
    page,
  }) => {
    await gotoHarness(page);
    const requests: string[] = [];
    page.on("request", (request) => requests.push(request.url()));
    const result = await page.evaluate(async () => {
      const sdk = window.localSdk as unknown as AnyLocalSdk;
      const assets = {
        async url(path: string) {
          return `memory://${path}`;
        },
        async bytes(path: string) {
          return new TextEncoder().encode(`fake:${path}`).buffer;
        },
      };
      const errors: string[] = [];
      for (const threads of [1, 2]) {
        try {
          await sdk.createLocalTranscriber({
            language: "en",
            assets,
            validateChecksums: false,
            threads,
          });
          errors.push("");
        } catch (cause) {
          errors.push(cause instanceof Error ? cause.message : String(cause));
        }
      }
      return { errors, isolated: window.crossOriginIsolated };
    });
    expect(result.errors.every((error: string) => error.length > 0)).toBe(true);
    expect(result.isolated).toBe(true);
    expect(requests.some((url) => url.endsWith("/dist/tinyasr-worker.js"))).toBe(true);
    expect(
      requests.some(
        (url) =>
          url.endsWith("/assets/tinyasr/tinyasr-relaxed.wasm") ||
          url.endsWith("/assets/tinyasr/tinyasr.wasm"),
      ),
    ).toBe(true);
    expect(
      requests.some(
        (url) =>
          url.endsWith("/assets/tinyasr/tinyasr-mt-relaxed.wasm") ||
          url.endsWith("/assets/tinyasr/tinyasr-mt.wasm"),
      ),
    ).toBe(true);
    expect(requests.filter((url) => url.includes("/v1/") || url.includes("/recordings"))).toEqual(
      [],
    );
  });
});
