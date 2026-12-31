import { readFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const ALLOWED = new Set([
  "tinyasr.wasm",
  "tinyasr-relaxed.wasm",
  "tinyasr-mt.wasm",
  "tinyasr-mt-relaxed.wasm",
]);

const assetRoot = resolve(
  dirname(fileURLToPath(import.meta.url)),
  "../../../../../packages/sap-client-sdk/assets/tinyasr",
);

/** Read a bundled tinyasr runtime asset by allowlisted name for the demo route. */
export async function readVoiceAsset(name: string): Promise<Uint8Array | null> {
  if (!ALLOWED.has(name)) return null;
  try {
    const bytes = await readFile(resolve(assetRoot, name));
    return new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  } catch {
    return null;
  }
}
