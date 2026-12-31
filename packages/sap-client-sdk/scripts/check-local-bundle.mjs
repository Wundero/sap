#!/usr/bin/env bun
/**
 * Guard the client-only `/local` entry point: no server/recording/upload/service-worker
 * imports or bundle markers, and a checked size budget (raw and gzipped).
 */
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, readdirSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { gzipSync } from "node:zlib";

const packageRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const entry = resolve(packageRoot, "src/local-entry.ts");
const MAX_RAW_BYTES = 160 * 1024;
const MAX_GZIP_BYTES = 40 * 1024;

const forbiddenModules = new Set([
  "index.ts",
  "local.ts",
  "live.ts",
  "recordings.ts",
  "delivery.ts",
  "capture.ts",
  "framing.ts",
  "sw.ts",
  "sw-register.ts",
  "transport.ts",
  "clients.ts",
  "upload-frame.ts",
  "opfs-store.ts",
  "opfs-worker.ts",
  "idb-store.ts",
  "primary-path.ts",
  "fallback-path.ts",
  "pcm-capture.ts",
  "voice.ts",
  "voice-core.ts",
  "voice-server.ts",
]);

function localImports(file) {
  const source = readFileSync(file, "utf8");
  const imports = [];
  const pattern = /(?:import|export)\s+(?:type\s+)?(?:[\s\S]*?\s+from\s+)?["'](\.[^"']+)["']/g;
  for (const match of source.matchAll(pattern)) {
    const specifier = match[1];
    if (specifier === undefined) continue;
    let target = resolve(dirname(file), specifier);
    if (!target.endsWith(".ts") && !target.endsWith(".tsx")) {
      target += ".ts";
    }
    imports.push(target);
  }
  return imports;
}

function checkImportGraph() {
  const seen = new Set();
  const queue = [entry];
  const violations = [];
  while (queue.length > 0) {
    const file = queue.shift();
    if (file === undefined || seen.has(file)) continue;
    seen.add(file);
    const name = file.split("/").pop();
    if (forbiddenModules.has(name)) violations.push(file);
    for (const next of localImports(file)) queue.push(next);
  }
  if (violations.length > 0) {
    throw new Error(`/local imports server/browser-only modules: ${violations.join(", ")}`);
  }
}

function checkWasmAssets() {
  const dir = resolve(packageRoot, "assets/tinyasr");
  const names = readdirSync(dir).filter((name) => name.endsWith(".wasm")).sort();
  const expected = [
    "tinyasr-mt-relaxed.wasm",
    "tinyasr-mt.wasm",
    "tinyasr-relaxed.wasm",
    "tinyasr.wasm",
  ];
  if (JSON.stringify(names) !== JSON.stringify(expected)) {
    throw new Error(`tinyasr wasm assets mismatch: expected ${expected.join(", ")}, got ${names.join(", ")}`);
  }
  for (const name of names) {
    const bytes = statSync(resolve(dir, name)).size;
    if (bytes >= 1024 * 1024) {
      throw new Error(`tinyasr asset ${name} is ${bytes} bytes; must be under 1 MiB`);
    }
  }
}

function checkBundle() {
  const temp = mkdtempSync(join(tmpdir(), "sap-local-bundle-"));
  try {
    const result = spawnSync(
      "bun",
      ["build", entry, "--outdir", temp, "--target", "browser"],
      { cwd: packageRoot, encoding: "utf8" },
    );
    if (result.status !== 0) {
      throw new Error(`bun build failed:\n${result.stderr}\n${result.stdout}`);
    }
    const output = readFileSync(join(temp, "local-entry.js"));
    const gzipBytes = gzipSync(output).byteLength;
    if (output.byteLength > MAX_RAW_BYTES) {
      throw new Error(
        `/local bundle is ${output.byteLength} bytes; budget is ${MAX_RAW_BYTES} bytes`,
      );
    }
    if (gzipBytes > MAX_GZIP_BYTES) {
      throw new Error(`/local bundle gzip size is ${gzipBytes} bytes; budget is ${MAX_GZIP_BYTES} bytes`);
    }
    const text = output.toString("utf8");
    const forbiddenMarkers = [
      "SdkTransport",
      "RecordingsClient",
      "ReliableAudioRecorder",
      "createProxyAssetResolver",
      "registerServiceWorker",
      "serviceWorker",
      "/v1/",
      "getAccessToken",
      "refreshToken",
      "Authorization",
      "uploadRecording",
    ];
    for (const marker of forbiddenMarkers) {
      if (text.includes(marker)) {
        throw new Error(`/local bundle contains forbidden marker '${marker}'`);
      }
    }
    const expectedExports = [
      "createLocalTranscriber",
      "prefetchModels",
      "LocalModelRegistry",
      "loadTinyAsrModel",
      "MODEL_CATALOG",
      "createLocalVoiceTranscriber",
    ];
    for (const name of expectedExports) {
      if (!text.includes(name)) {
        throw new Error(`/local bundle is missing exported symbol '${name}'`);
      }
    }
    console.log(
      `/local bundle ok: ${output.byteLength} bytes raw, ${gzipBytes} bytes gzipped (budget ${MAX_RAW_BYTES}/${MAX_GZIP_BYTES})`,
    );
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
}

checkImportGraph();
checkWasmAssets();
checkBundle();
