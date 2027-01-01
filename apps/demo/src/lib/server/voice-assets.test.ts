import { expect, test } from "bun:test";
import { readVoiceAsset } from "./voice-assets";

test("voice asset route reads allowlisted tinyasr wasm and rejects traversal", async () => {
  const wasm = await readVoiceAsset("tinyasr-relaxed.wasm");
  expect(wasm).not.toBeNull();
  expect(wasm!.byteLength).toBeGreaterThan(1024 * 100);
  expect(await readVoiceAsset("../LICENSE")).toBeNull();
  expect(await readVoiceAsset("tinyasr-worker.js")).toBeNull();
  expect(await readVoiceAsset("missing.wasm")).toBeNull();
});
