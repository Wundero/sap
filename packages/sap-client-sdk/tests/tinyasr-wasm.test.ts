import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { readFileSync, statSync } from "node:fs";
import { TinyAsrEngine } from "../src/tinyasr-engine";

const assets = new URL("../assets/tinyasr/", import.meta.url);
const expectedHashes: Record<string, string> = {
  "tinyasr.wasm": "feaf674f85b66ff80243397f3c10f103d5eef92ffae277490601ea45af2eb0e7",
  "tinyasr-relaxed.wasm": "02f5b68c069a71596817992adfdfeb1657e979b39fdb9463c48ecbef7acf1e1d",
  "tinyasr-mt.wasm": "80207fee72bef4b7302531f47707c33529e33c2d49f2e6cb9b9f227e8c91676e",
  "tinyasr-mt-relaxed.wasm": "a129bb4e1eb5beabd3bdf544fc0491c7d3231d2f01aad5d1273eeb960dc4923f",
};

test("shipped tinyasr WebAssembly assets are under 1 MiB with pinned hashes", () => {
  for (const [name, hash] of Object.entries(expectedHashes)) {
    const path = new URL(name, assets);
    const bytes = readFileSync(path);
    expect(statSync(path).size).toBeLessThan(1024 * 1024);
    expect(createHash("sha256").update(bytes).digest("hex")).toBe(hash);
    expect(WebAssembly.validate(bytes)).toBe(true);
  }
});

test("the same tinyasr WebAssembly path instantiates and validates models under Bun", () => {
  for (const name of ["tinyasr.wasm", "tinyasr-relaxed.wasm"]) {
    const bytes = readFileSync(new URL(name, assets));
    const engine = TinyAsrEngine.instantiate(bytes);
    expect(engine.version).toBe(10);
    expect(engine.threadCount).toBe(1);
    expect(() =>
      engine.loadModels(new Uint8Array([1, 2, 3]), new Uint8Array([4, 5, 6])),
    ).toThrow(/model file|truncated|invalid/i);
    expect(() => engine.loadLid(new Uint8Array([1, 2, 3]))).toThrow("tinylid");
    engine.dispose();
    engine.dispose();
    expect(engine.isClosed).toBe(true);
  }
});
