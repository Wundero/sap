import { expect, test } from "@playwright/test";
import { createHash, randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { gotoHarness } from "./helpers";

type AnySdk = Record<string, any>;

const directModelRaw = new Uint8Array(
  readFileSync(new URL("./fixtures/direct-model/model.bin", import.meta.url)),
);
const directModelGzip = new Uint8Array(
  readFileSync(new URL("./fixtures/direct-model/model.bin.gz", import.meta.url)),
);
const rawSha256 = createHash("sha256").update(directModelRaw).digest("hex");
const gzipSha256 = createHash("sha256").update(directModelGzip).digest("hex");
const MIRROR = "http://127.0.0.1:4000/direct-mirror";
const PINNED_ROOT = `https://huggingface.co/sap-test/direct/resolve/${"a".repeat(40)}`;

function fixtureCatalog(suffix: string): Array<Record<string, unknown>> {
  const model = (
    id: string,
    file: string,
    extra: Record<string, unknown> = {},
  ): Record<string, unknown> => ({
    id,
    name: id,
    version: "test@v1",
    license: "Apache-2.0",
    attribution: "Test attribution",
    files: [
      {
        name: file,
        url: `${PINNED_ROOT}/${file}`,
        sha256: rawSha256,
        sizeBytes: directModelRaw.length,
        mediaType: "application/octet-stream",
      },
    ],
    ...extra,
  });
  return [
    {
      id: "direct-gzip",
      name: "Direct gzip",
      version: "test@v1",
      license: "Apache-2.0",
      attribution: "Test attribution",
      files: [
        {
          name: "pack.tzf",
          downloadName: "pack.tzf.gz",
          url: `${PINNED_ROOT}/pack.tzf.gz`,
          sha256: gzipSha256,
          sizeBytes: directModelGzip.length,
          mediaType: "application/octet-stream",
          compression: "gzip",
          runtimeSha256: rawSha256,
          runtimeSizeBytes: directModelRaw.length,
        },
      ],
    },
    model("wrong", "wrong.bin"),
    model("missing", "missing.bin"),
    model(`retry-${suffix}`, `flaky-429-${suffix}.bin`),
    model(`exhausted-${suffix}`, `always-429-${suffix}.bin`),
    model(`slow-${suffix}`, `slow-${suffix}.bin`),
  ];
}

test.describe("direct public-host model assets (browser)", () => {
  test("downloads and verifies gzip assets with and without COOP/COEP and reuses cache offline", async ({
    page,
  }) => {
    test.setTimeout(60_000);
    const mirrorRequests: string[] = [];
    page.on("request", (request) => {
      if (request.url().includes("/direct-mirror/")) mirrorRequests.push(request.url());
    });
    const suffix = randomUUID().slice(0, 8);
    const catalog = fixtureCatalog(suffix);
    for (const isolated of [true, false]) {
      mirrorRequests.length = 0;
      await page.goto(`/index.html${isolated ? "" : "?no-coi=1"}`);
      await page.waitForFunction(() => window.sdk !== undefined);
      const cacheName = `direct-${isolated}-${randomUUID().slice(0, 8)}`;
      const result = await page.evaluate(
        async ({ catalog, baseUrl, cacheName }) => {
          const sdk = window.sdk as unknown as AnySdk;
          const isIsolated = window.crossOriginIsolated;
          const resolver = sdk.createDirectAssetResolver("direct-gzip", {
            catalog,
            baseUrl,
            cacheName,
          });
          const first = new Uint8Array(await resolver.bytes("pack.tzf"));
          await new Promise((resolve) => setTimeout(resolve, 25));
          const second = new Uint8Array(await resolver.bytes("pack.tzf"));
          Object.defineProperty(navigator, "onLine", { configurable: true, value: false });
          const third = new Uint8Array(await resolver.bytes("pack.tzf"));
          const fresh = sdk.createDirectAssetResolver("direct-gzip", {
            catalog,
            baseUrl,
            cacheName: `${cacheName}-fresh`,
          });
          let offlineError: Record<string, unknown> | null = null;
          try {
            await fresh.bytes("pack.tzf");
          } catch (error) {
            const value = error as { name?: string; code?: string; message?: string };
            offlineError = { name: value.name, code: value.code, message: value.message };
          }
          return {
            isIsolated,
            first: [...first],
            second: [...second],
            third: [...third],
            offlineError,
          };
        },
        { catalog, baseUrl: MIRROR, cacheName },
      );
      expect(result.isIsolated).toBe(isolated);
      expect(result.first).toEqual([...directModelRaw]);
      expect(result.second).toEqual([...directModelRaw]);
      expect(result.third).toEqual([...directModelRaw]);
      expect(result.offlineError).toMatchObject({ name: "ModelAssetError", code: "offline" });
      // Only the first download touched the network; cache hits and offline failure sent none.
      expect(mirrorRequests).toHaveLength(1);
    }
  });

  test("recovers from 429 and reports 404, checksum, rate-limit, and cancellation errors", async ({
    page,
  }) => {
    await gotoHarness(page);
    const suffix = randomUUID().slice(0, 8);
    const catalog = fixtureCatalog(suffix);
    const result = await page.evaluate(
      async ({ catalog, baseUrl, suffix }) => {
        const sdk = window.sdk as unknown as AnySdk;
        const run = async (
          id: string,
          path: string,
          options: Record<string, unknown> = {},
        ) => {
          const resolver = sdk.createDirectAssetResolver(id, {
            catalog,
            baseUrl,
            cache: false,
            ...options,
          });
          try {
            const bytes = (await resolver.bytes(path)) as ArrayBuffer;
            return { ok: true, length: bytes.byteLength };
          } catch (error) {
            const value = error as {
              name?: string;
              code?: string;
              status?: number;
              message?: string;
            };
            return {
              ok: false,
              name: value.name,
              code: value.code,
              status: value.status,
              message: value.message,
            };
          }
        };
        const wrong = await run("wrong", "wrong.bin");
        const missing = await run("missing", "missing.bin");
        const retry = await run(`retry-${suffix}`, `flaky-429-${suffix}.bin`);
        const exhausted = await run(`exhausted-${suffix}`, `always-429-${suffix}.bin`, {
          maxRetries: 1,
          retryDelayMs: 0,
        });
        const controller = new AbortController();
        const slow = sdk.createDirectAssetResolver(`slow-${suffix}`, {
          catalog,
          baseUrl,
          cache: false,
        });
        const pending = slow.bytes(`slow-${suffix}.bin`, { signal: controller.signal });
        setTimeout(() => controller.abort(), 200);
        let cancelled: Record<string, unknown>;
        try {
          await pending;
          cancelled = { ok: true };
        } catch (error) {
          const value = error as { name?: string; code?: string; message?: string };
          cancelled = { ok: false, name: value.name, code: value.code, message: value.message };
        }
        return { wrong, missing, retry, exhausted, cancelled };
      },
      { catalog, baseUrl: MIRROR, suffix },
    );
    expect(result.wrong).toMatchObject({ ok: false, code: "checksum_mismatch" });
    expect(result.missing).toMatchObject({ ok: false, code: "not_found", status: 404 });
    expect(String(result.missing.message)).toContain("HTTP 404");
    expect(result.retry).toMatchObject({ ok: true, length: directModelRaw.length });
    expect(result.exhausted).toMatchObject({ ok: false, code: "rate_limited", status: 429 });
    expect(String(result.exhausted.message)).toContain("mirror");
    expect(result.cancelled).toMatchObject({ ok: false, name: "AbortError" });
  });

  test("exposes catalog licences and custom mirror URLs for every model", async ({ page }) => {
    await gotoHarness(page);
    const result = await page.evaluate(
      async ({ baseUrl }) => {
        const sdk = window.sdk as unknown as AnySdk;
        const catalog = sdk.MODEL_CATALOG as Array<{
          id: string;
          license: string;
          attribution: string;
          files: Array<{ name: string; downloadName?: string }>;
        }>;
        const summary = catalog.map((model) => ({
          id: model.id,
          license: model.license,
          attribution: model.attribution,
        }));
        for (const model of catalog) {
          const resolver = sdk.createDirectAssetResolver(model.id, { baseUrl, cache: false });
          for (const file of model.files) {
            const expected = `${baseUrl}/${encodeURIComponent(file.downloadName ?? file.name)}`;
            const actual = await resolver.url(file.name);
            if (actual !== expected) {
              throw new Error(`mirror mismatch ${model.id}/${file.name}: ${actual} != ${expected}`);
            }
          }
        }
        const tinyasr = sdk.catalogModel("tinyasr");
        const sileroLicense = sdk.catalogAssetLicense(
          tinyasr,
          sdk.catalogAsset("tinyasr", "silero_vad.onnx"),
        );
        return {
          summary,
          sileroLicense,
          defaultUrl: await sdk
            .createDirectAssetResolver("cactus-whistle")
            .url("whistle.cact"),
          tinyasrUrl: await sdk.createDirectAssetResolver("tinyasr").url("en-ru-uk.tzf"),
        };
      },
      { baseUrl: MIRROR },
    );
    expect(result.summary.map((entry: { id: string }) => entry.id)).toEqual(
      expect.arrayContaining([
        "cactus-whistle",
        "moonshine-tiny",
        "moonshine-small",
        "parakeet-v3",
        "tinyasr",
      ]),
    );
    for (const entry of result.summary as Array<{ license: string; attribution: string }>) {
      expect(entry.license.length).toBeGreaterThan(0);
      expect(entry.attribution.length).toBeGreaterThan(0);
    }
    expect(result.sileroLicense).toEqual({ license: "MIT", attribution: "Silero VAD (MIT)." });
    expect(result.defaultUrl).toContain(
      "https://huggingface.co/Cactus-Compute/whistle/resolve/",
    );
    expect(result.tinyasrUrl).toContain(
      "https://huggingface.co/TelegramMessenger/TinyASR/resolve/0b8ad96",
    );
  });

  test("downloads real pinned public-host files directly", async ({ page }) => {
    test.skip(
      process.env.SAP_TEST_PUBLIC_MODELS !== "1",
      "set SAP_TEST_PUBLIC_MODELS=1 to exercise real public model hosts",
    );
    test.setTimeout(120_000);
    await gotoHarness(page);
    const result = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const cacheName = `sap-public-direct-${Date.now()}`;
      const moonshine = (await sdk
        .createDirectAssetResolver("moonshine-tiny", { cacheName })
        .bytes("streaming_config.json")) as ArrayBuffer;
      const parakeet = (await sdk
        .createDirectAssetResolver("parakeet-v3", { cacheName })
        .bytes("vocab.txt")) as ArrayBuffer;
      const tinyasr = (await sdk
        .createDirectAssetResolver("tinyasr", { cacheName })
        .bytes("silero_vad.onnx")) as ArrayBuffer;
      return {
        moonshine: moonshine.byteLength,
        parakeet: parakeet.byteLength,
        tinyasr: tinyasr.byteLength,
      };
    });
    expect(result).toEqual({ moonshine: 509, parakeet: 93_939, tinyasr: 2_204_103 });
  });
});
