import { expect, test } from "bun:test";
import {
  LocalModelRegistry,
  LocalTranscriptionSession,
  ModelAssetError,
  PINNED_MODEL_FILES,
  builtInModels,
  createDirectAssetResolver,
  createProxyAssetResolver,
  detectWebGpuCapability,
  fromPcmStream,
  fromSegmentFunction,
  loadCactusWhistle,
  loadMoonshineModel,
  loadParakeetModel,
  requestPersistentModelStorage,
  type LocalModelAssetResolver,
  type LocalModelDescriptor,
  type LocalPcmFrame,
  type LocalTranscriptUpdate,
  type LocalTranscriberInstance,
  type ModelDownloadProgress,
} from "../src/local";
import {
  MODEL_CATALOG,
  catalogAssetLicense,
  catalogModel,
  type ModelCatalogEntry,
} from "../src/model-catalog";

test("registry defaults to tinyasr, falls back by capability, and validates explicit models", () => {
  const registry = new LocalModelRegistry();
  expect(registry.select({ language: "fr", profile: "fast" }).model.id).toBe("tinyasr");
  expect(registry.select({ language: "en", profile: "fast" }).model.id).toBe("tinyasr");
  expect(registry.select({ language: "es", profile: "fast" }).model.id).toBe("tinyasr");
  expect(registry.select({ language: "auto" })).toMatchObject({
    model: { id: "tinyasr" },
    unknownLanguage: true,
  });
  expect(registry.select({ profile: "fast" })).toMatchObject({
    model: { id: "tinyasr" },
    unknownLanguage: true,
  });
  expect(registry.select({ modelId: "moonshine-small", language: "en" }).model.id).toBe(
    "moonshine-small",
  );
  expect(() => registry.select({ modelId: "moonshine-small", language: "fr" })).toThrow(
    "does not support language",
  );
  expect(() => registry.select({ modelId: "moonshine-tiny", language: "auto" })).toThrow(
    "cannot detect language",
  );
  expect(() => registry.select({ modelId: "moonshine-tiny" })).toThrow(
    "cannot detect language",
  );
  expect(registry.select({ modelId: "tinyasr", language: "AUTO" }).model.id).toBe("tinyasr");
  expect(() => registry.select({ modelId: "missing" })).toThrow(
    "unknown local transcription model",
  );

  const withoutTinyAsr = new LocalModelRegistry(
    builtInModels().filter((model) => model.id !== "tinyasr"),
  );
  expect(withoutTinyAsr.select({ language: "fr", profile: "fast" }).model.id).toBe(
    "cactus-whistle",
  );
  expect(withoutTinyAsr.select({ language: "en", profile: "fast" }).model.id).toBe(
    "cactus-whistle",
  );
  expect(withoutTinyAsr.select({ language: "es", profile: "fast" }).model.id).toBe(
    "cactus-whistle",
  );
  expect(
    withoutTinyAsr.select({ language: "en", profile: "high", hasWebGpu: true }).model.id,
  ).toBe("parakeet-v3");
  expect(
    withoutTinyAsr.select({ language: "en", profile: "high", hasWebGpu: false }).model.id,
  ).toBe("moonshine-small");
  expect(withoutTinyAsr.select({ language: "xx", profile: "fast" })).toMatchObject({
    model: { id: "cactus-whistle" },
    unknownLanguage: true,
  });
});

test("segment provider is lazy and drafts wait for committed audio", async () => {
  let loaded = 0;
  const provider = fromSegmentFunction(async (pcm, context) => {
    expect(pcm.length).toBe(3);
    expect(context.startMs).toBe(100);
    return "bonjour";
  });
  const emitted: LocalTranscriptUpdate[] = [];
  const session = new LocalTranscriptionSession(
    {
      language: "fr",
      provider: async () => {
        loaded += 1;
        return provider;
      },
    },
    (update) => {
      emitted.push(update);
    },
  );
  expect(loaded).toBe(0);
  await session.transcribeFrame({
    samples: Float32Array.of(0.1, 0.2, 0.3),
    sampleRate: 16_000,
    startMs: 100,
    endMs: 300,
    streamId: 0,
    channelIndex: 0,
  });
  expect(loaded).toBe(1);
  expect(emitted).toHaveLength(0);
  session.setCommittedMs(299);
  expect(emitted).toHaveLength(0);
  session.setCommittedMs(300);
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(emitted).toHaveLength(1);
  expect(emitted[0]?.text).toBe("bonjour");
});

test("stale local draft revisions are ignored", async () => {
  const provider: LocalTranscriberInstance = {
    async *transcribe() {
      yield { draftId: "range-1", revision: 2, text: "new", startMs: 0, endMs: 100 };
      yield { draftId: "range-1", revision: 1, text: "stale", startMs: 0, endMs: 100 };
    },
  };
  const updates: LocalTranscriptUpdate[] = [];
  const session = new LocalTranscriptionSession({ provider }, (update) => {
    updates.push(update);
  });
  await session.transcribeFrames(
    (async function* () {
      yield {
        samples: Float32Array.of(0.1),
        sampleRate: 16_000 as const,
        startMs: 0,
        endMs: 100,
        streamId: 0,
        channelIndex: 0,
      };
    })(),
  );
  session.setCommittedMs(100);
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(updates.map((update) => update.text)).toEqual(["new"]);
  expect(updates[0]?.revision).toBe(2);
});


test("fromPcmStream string providers use consumed frame timing for commit gating", async () => {
  const provider = fromPcmStream(async (stream) => {
    for await (const _chunk of stream) {
      // Drain the PCM stream.
    }
    return "done";
  });
  const emitted: LocalTranscriptUpdate[] = [];
  const session = new LocalTranscriptionSession({ language: "en", provider }, (update) => {
    emitted.push(update);
  });
  await session.transcribeFrame({
    samples: Float32Array.of(0.1, 0.2),
    sampleRate: 16_000,
    startMs: 100,
    endMs: 300,
    streamId: 2,
    channelIndex: 1,
  });
  expect(emitted).toHaveLength(0);
  session.setCommittedMs(300);
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(emitted).toHaveLength(1);
  expect(emitted[0]).toMatchObject({
    text: "done",
    startMs: 100,
    endMs: 300,
    streamId: 2,
    channelIndex: 1,
  });
});

test("detects WebGPU capability and selects Parakeet for high profile", async () => {
  const originalNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: { gpu: { requestAdapter: async () => ({}) } },
  });
  try {
    expect(await detectWebGpuCapability()).toBe(true);
    const loaded: string[] = [];
    const emitted: LocalTranscriptUpdate[] = [];
    const models = builtInModels()
      .filter((model) => model.id !== "tinyasr")
      .map((model) =>
        model.id === "parakeet-v3"
          ? {
              ...model,
              load: async (): Promise<LocalTranscriberInstance> => {
                loaded.push(model.id);
                return {
                  async *transcribe() {
                    yield { text: "parakeet", startMs: 0, endMs: 100 };
                  },
                };
              },
            }
          : model,
      );
    const session = new LocalTranscriptionSession(
      {
        registry: new LocalModelRegistry(models),
        language: "en",
        profile: "high",
      },
      (update) => emitted.push(update),
    );
    await session.transcribeFrame({
      samples: Float32Array.of(0.1),
      sampleRate: 16_000,
      startMs: 0,
      endMs: 100,
      streamId: 0,
      channelIndex: 0,
    });
    expect(loaded).toEqual(["parakeet-v3"]);
    session.setCommittedMs(100);
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(emitted[0]?.text).toBe("parakeet");
  } finally {
    if (originalNavigator === undefined) Reflect.deleteProperty(globalThis, "navigator");
    else Object.defineProperty(globalThis, "navigator", originalNavigator);
  }
});

test("model load and runtime failures fall back once to the fast model", async () => {
  const loaded: string[] = [];
  const failed = {
    async *transcribe(): AsyncIterable<LocalTranscriptUpdate> {
      throw new Error("high model failed");
      yield { text: "unreachable", startMs: 0, endMs: 1 };
    },
  };
  const fast = {
    async *transcribe(input: { frames: AsyncIterable<{ startMs: number; endMs: number }> }) {
      for await (const frame of input.frames) {
        yield { text: "fast model", startMs: frame.startMs, endMs: frame.endMs, final: true };
      }
    },
  };
  const fallbackIds = new Set(["moonshine-small", "moonshine-tiny"]);
  const models = builtInModels()
    .filter((model) => fallbackIds.has(model.id))
    .map((model) => {
    if (model.id === "parakeet-v3") {
      return {
        ...model,
        load: async () => {
          loaded.push(model.id);
          return failed;
        },
      };
    }
    if (model.id === "moonshine-tiny") {
      return {
        ...model,
        load: async () => {
          loaded.push(model.id);
          return fast;
        },
      };
    }
    if (model.id === "moonshine-small") {
      return {
        ...model,
        load: async () => {
          loaded.push(model.id);
          return failed;
        },
      };
    }
    return model;
  });
  const registry = new LocalModelRegistry(models);
  const updates: LocalTranscriptUpdate[] = [];
  const session = new LocalTranscriptionSession(
    { registry, language: "en", profile: "high", hasWebGpu: false },
    (update) => updates.push(update),
  );
  await session.transcribeFrame({
    samples: Float32Array.of(0.1),
    sampleRate: 16_000,
    startMs: 0,
    endMs: 100,
    streamId: 0,
    channelIndex: 0,
  });
  expect(loaded).toEqual(["moonshine-small", "moonshine-tiny"]);
  session.setCommittedMs(100);
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(updates[0]?.text).toBe("fast model");

  loaded.length = 0;
  const loadFailureModels = builtInModels()
    .filter((model) => fallbackIds.has(model.id))
    .map((model) => {
    if (model.id === "moonshine-small") {
      return {
        ...model,
        load: async (): Promise<LocalTranscriberInstance> => {
          loaded.push(model.id);
          throw new Error("cannot load high");
        },
      };
    }
    if (model.id === "moonshine-tiny") {
      return {
        ...model,
        load: async (): Promise<LocalTranscriberInstance> => {
          loaded.push(model.id);
          throw new Error("cannot load fast");
        },
      };
    }
    return model;
  });
  const failingSession = new LocalTranscriptionSession({
    registry: new LocalModelRegistry(loadFailureModels),
    language: "en",
    profile: "high",
    hasWebGpu: false,
  });
  await expect(failingSession.load()).rejects.toThrow("cannot load high");
  expect(loaded).toEqual(["moonshine-small", "moonshine-tiny"]);
});


function pcmFrame(
  startMs: number,
  endMs: number,
  options: { streamId?: number; channelIndex?: number; value?: number } = {},
): LocalPcmFrame {
  const samples = new Float32Array(Math.round(((endMs - startMs) * 16_000) / 1000));
  samples.fill(options.value ?? 0.1);
  return {
    samples,
    sampleRate: 16_000,
    startMs,
    endMs,
    streamId: options.streamId ?? 0,
    channelIndex: options.channelIndex ?? 0,
  };
}

function memoryAssets(
  bytesByFile: Record<string, Uint8Array>,
): LocalModelAssetResolver {
  return {
    url: async (path) => `memory://models/${path}`,
    bytes: async (path) => {
      const bytes = bytesByFile[path];
      if (bytes === undefined) throw new Error(`missing fixture ${path}`);
      return Uint8Array.from(bytes).buffer;
    },
  };
}

function dummyModelBytes(files: readonly { name: string }[]): Record<string, Uint8Array> {
  return Object.fromEntries(files.map((file, index) => [file.name, Uint8Array.of(index + 1)]));
}

test("pinned SDK asset metadata matches the shipped server manifest", async () => {
  const manifestText = await Bun.file(
    new URL("../../../config/on-device-models.json", import.meta.url),
  ).text();
  const manifest = JSON.parse(manifestText) as {
    models: Array<{
      id: string;
      license: string | null;
      files: Array<{ name: string; sha256: string; size_bytes: number }>;
    }>;
  };
  for (const model of builtInModels()) {
    if (model.id === "tinyasr") {
      expect(PINNED_MODEL_FILES.tinyasr).toHaveLength(catalogModel("tinyasr")!.files.length);
      expect(model.languages).toContain("en");
      expect(model.detectsLanguage).toBe(true);
      continue;
    }
    const shipped = manifest.models.find((entry) => entry.id === model.id);
    expect(shipped).toBeDefined();
    expect(shipped!.license).toBe(model.license);
    expect(
      shipped!.files.map((file) => ({
        name: file.name,
        sha256: file.sha256,
        sizeBytes: file.size_bytes,
      })),
    ).toEqual(PINNED_MODEL_FILES[model.id]);
  }
});

test("built-in models pin real assets, sizes, languages, and licenses", () => {
  const models = builtInModels();
  for (const model of models) {
    const files = PINNED_MODEL_FILES[model.id];
    expect(files).toBeDefined();
    expect(files!.length).toBeGreaterThan(0);
    for (const file of files!) {
      expect(file.sha256).toMatch(/^[0-9a-f]{64}$/);
      expect(file.sizeBytes).toBeGreaterThan(0);
    }
    if (model.id !== "tinyasr") {
      expect(files!.reduce((sum, file) => sum + file.sizeBytes, 0)).toBe(model.sizeBytes);
    } else {
      expect(model.sizeBytes).toBeUndefined();
    }
    expect(model.license.length).toBeGreaterThan(0);
  }
  expect(models.find((model) => model.id === "moonshine-tiny")?.languages).toEqual(["en"]);
  expect(models.find((model) => model.id === "moonshine-small")?.languages).toEqual(["en"]);
  // Parakeet v3 ships NVIDIA's 25 European languages, not Arabic.
  expect(models.find((model) => model.id === "parakeet-v3")?.languages).toContain("ru");
  expect(models.find((model) => model.id === "parakeet-v3")?.languages).not.toContain("ar");
});

test("Cactus Whistle loader windows long audio and releases its session on close", async () => {
  let closed = 0;
  const calls: Array<{ samples: number; language?: string }> = [];
  const runtime = {
    async createWhistle(options: { model: Uint8Array; modelSha256: string }) {
      expect(options.modelSha256).toBe(PINNED_MODEL_FILES["cactus-whistle"]![0]!.sha256);
      expect(options.model.byteLength).toBe(1);
      return {
        async transcribe(samples: Float32Array, options?: { language?: string }) {
          calls.push({ samples: samples.length, language: options?.language });
          return { text: `samples:${samples.length}`, language: "en" };
        },
        async close() {
          closed += 1;
        },
      };
    },
  };
  const progress: ModelDownloadProgress[] = [];
  const assets = memoryAssets(
    dummyModelBytes(PINNED_MODEL_FILES["cactus-whistle"]!),
  );
  const instance = await loadCactusWhistle(assets, {
    runtime,
    validateChecksums: false,
    windowMs: 2_000,
    minUpdateMs: 500,
    onDownloadProgress: (entry) => progress.push(entry),
    signal: new AbortController().signal,
  });
  const updates: LocalTranscriptUpdate[] = [];
  for await (const update of instance.transcribe({
    language: "fr",
    frames: (async function* () {
      for (let start = 0; start < 5_000; start += 100) {
        yield pcmFrame(start, start + 100);
      }
    })(),
  })) {
    updates.push(update);
  }
  expect(progress.at(-1)).toMatchObject({
    modelId: "cactus-whistle",
    file: "whistle.cact",
    filesLoaded: 1,
    filesTotal: 1,
  });
  expect(progress.some((entry) => entry.fraction !== undefined)).toBe(true);
  expect(calls.every((call) => call.language === "fr")).toBe(true);
  // Three windows: 0-2000, 2000-4000, and the final 4000-5000 remainder.
  const finals = updates.filter((update) => update.final === true);
  expect(finals.map((update) => [update.startMs, update.endMs])).toEqual([
    [0, 2000],
    [2000, 4000],
    [4000, 5000],
  ]);
  expect(new Set(finals.map((update) => update.draftId)).size).toBe(3);
  // Provisional updates reuse the window draft id and increase revision instead of appending.
  const firstWindow = updates.filter((update) => update.draftId === finals[0]!.draftId);
  expect(firstWindow.length).toBeGreaterThan(1);
  expect(firstWindow.map((update) => update.revision)).toEqual(
    firstWindow.map((_, index) => index + 1),
  );
  expect(firstWindow.every((update) => update.startMs === 0 && update.endMs! <= 2000)).toBe(true);
  expect(finals[0]!.text).toBe("samples:32000");
  expect(finals[2]!.text).toBe("samples:16000");
  await instance.close?.();
  await instance.close?.();
  expect(closed).toBe(1);
  expect(() => instance.transcribe({ frames: (async function* () {})() })).toThrow(
    "Cactus Whistle session is closed",
  );
});

test("Moonshine loader uses the real streaming API and emits replacing line updates", async () => {
  let closedTranscriber = 0;
  let closedStream = 0;
  let loadedOptions: Record<string, unknown> | undefined;
  const addedAudio: number[] = [];
  const forceFlags: Array<number | undefined> = [];
  const snapshots = [
    {
      lines: [
        { id: "100", text: "hello", startTime: 0, duration: 0.5, isComplete: false },
      ],
    },
    {
      lines: [
        { id: "100", text: "hello world", startTime: 0, duration: 1, isComplete: true },
      ],
    },
  ];
  let pass = 0;
  const runtime = {
    ModelArch: { TinyStreaming: 2, SmallStreaming: 4 },
    TranscribeFlags: { ForceUpdate: 1 },
    Transcriber: {
      async load(options: Record<string, unknown>) {
        loadedOptions = options;
        return {
          createStream(streamOptions: { updateInterval?: number }) {
            expect(streamOptions.updateInterval).toBe(0.5);
            return {
              start() {},
              addAudio(audio: Float32Array) {
                addedAudio.push(audio.length);
              },
              transcribe(flags?: number) {
                forceFlags.push(flags);
                if (flags === 1) {
                  return {
                    lines: [
                      {
                        id: "200",
                        text: "trailing",
                        startTime: 1,
                        duration: 0.5,
                        isComplete: true,
                      },
                    ],
                  };
                }
                const transcript = snapshots[Math.min(pass, snapshots.length - 1)]!;
                pass += 1;
                return transcript;
              },
              close() {
                closedStream += 1;
              },
            };
          },
          close() {
            closedTranscriber += 1;
          },
        };
      },
    },
  };
  const assets = memoryAssets(dummyModelBytes(PINNED_MODEL_FILES["moonshine-tiny"]!));
  const instance = await loadMoonshineModel("tiny", assets, {
    runtime,
    validateChecksums: false,
  });
  expect(loadedOptions).toMatchObject({ modelArch: 2 });
  expect(Object.keys(loadedOptions!.files as Record<string, Uint8Array>).sort()).toEqual(
    PINNED_MODEL_FILES["moonshine-tiny"]!.map((file) => file.name).sort(),
  );
  const updates: LocalTranscriptUpdate[] = [];
  const session = new LocalTranscriptionSession(
    { language: "en", provider: instance },
    (update) => {
      updates.push(update);
    },
  );
  await session.transcribeFrame(pcmFrame(0, 500));
  await session.transcribeFrame(pcmFrame(500, 1_000));
  expect(addedAudio).toEqual([8_000, 8_000]);
  session.setCommittedMs(2_000);
  await session.close();
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(updates.map((update) => update.text)).toEqual(["hello", "hello world", "trailing"]);
  expect(updates[1]).toMatchObject({
    draftId: updates[0]!.draftId,
    revision: 2,
    startMs: 0,
    endMs: 1000,
    final: true,
  });
  expect(updates[2]).toMatchObject({
    text: "trailing",
    startMs: 1000,
    endMs: 1500,
    final: true,
  });
  expect(forceFlags.filter((flag) => flag === 1)).toHaveLength(1);
  await instance.close?.();
  await instance.close?.();
  expect(closedStream).toBe(1);
  expect(closedTranscriber).toBe(1);
});

test("windowed provider finalizes incremental trailing audio on session close", async () => {
  const languages: Array<string | undefined> = [];
  const runtime = {
    async createWhistle() {
      return {
        async transcribe(samples: Float32Array, options?: { language?: string }) {
          languages.push(options?.language);
          return { text: `samples:${samples.length}`, language: "en" };
        },
      };
    },
  };
  const assets = memoryAssets(dummyModelBytes(PINNED_MODEL_FILES["cactus-whistle"]!));

  const shortInstance = await loadCactusWhistle(assets, {
    runtime,
    validateChecksums: false,
    windowMs: 2_000,
    minUpdateMs: 1_000,
  });
  const shortUpdates: LocalTranscriptUpdate[] = [];
  const shortSession = new LocalTranscriptionSession(
    { language: "fr", provider: shortInstance },
    (update) => {
      shortUpdates.push(update);
    },
  );
  for (let start = 0; start < 500; start += 100) {
    await shortSession.transcribeFrame(pcmFrame(start, start + 100));
  }
  expect(shortUpdates).toHaveLength(0);
  shortSession.setCommittedMs(500);
  await shortSession.close();
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(shortUpdates).toHaveLength(1);
  expect(shortUpdates[0]).toMatchObject({
    text: "samples:8000",
    startMs: 0,
    endMs: 500,
    final: true,
  });

  const longInstance = await loadCactusWhistle(assets, {
    runtime,
    validateChecksums: false,
    windowMs: 2_000,
    minUpdateMs: 1_000,
  });
  const longUpdates: LocalTranscriptUpdate[] = [];
  const longSession = new LocalTranscriptionSession(
    { language: "en", provider: longInstance },
    (update) => {
      longUpdates.push(update);
    },
  );
  for (let start = 0; start < 2_500; start += 100) {
    await longSession.transcribeFrame(pcmFrame(start, start + 100));
  }
  longSession.setCommittedMs(3_000);
  await longSession.close();
  await new Promise((resolve) => setTimeout(resolve, 0));
  const finals = longUpdates.filter((update) => update.final === true);
  expect(finals.map((update) => [update.startMs, update.endMs, update.text])).toEqual([
    [0, 2_000, "samples:32000"],
    [2_000, 2_500, "samples:8000"],
  ]);
  expect(languages).toContain("fr");
  expect(languages).toContain("en");
});

test("Parakeet loader falls back from WebGPU to WASM, windows audio, and releases memory", async () => {
  const backends: string[] = [];
  const releases: string[] = [];
  const calls: Array<{ samples: number; timeOffset?: number }> = [];
  const runtime = {
    async fromUrls(options: {
      backend?: string;
      encoderUrl?: string;
      decoderUrl?: string;
      tokenizerUrl?: string;
      preprocessorBackend?: string;
      wasmPaths?: string;
    }) {
      backends.push(options.backend ?? "");
      expect(options.preprocessorBackend).toBe("js");
      expect(options.wasmPaths).toBe("/ort-wasm/");
      expect(options.encoderUrl).toMatch(/^blob:/);
      expect(options.decoderUrl).toMatch(/^blob:/);
      expect(options.tokenizerUrl).toMatch(/^blob:/);
      if (options.backend === "webgpu-hybrid") {
        throw new Error("WebGPU encoder failed to compile");
      }
      return {
        encoderSession: { release: async () => void releases.push("encoder") },
        joinerSession: { release: () => void releases.push("joiner") },
        clearIncrementalCache() {},
        resetMelCache() {},
        async transcribeLongAudio(
          samples: Float32Array,
          _sampleRate: number,
          options?: { timeOffset?: number },
        ) {
          calls.push({ samples: samples.length, timeOffset: options?.timeOffset });
          return { text: `parakeet:${samples.length}` };
        },
      };
    },
  };
  const assets = memoryAssets(dummyModelBytes(PINNED_MODEL_FILES["parakeet-v3"]!));
  const instance = await loadParakeetModel(assets, {
    runtime,
    validateChecksums: false,
    hasWebGpu: true,
    wasmPaths: "/ort-wasm/",
    windowMs: 1_500,
    minUpdateMs: 500,
  });
  expect(backends).toEqual(["webgpu-hybrid", "wasm"]);
  const updates: LocalTranscriptUpdate[] = [];
  for await (const update of instance.transcribe({
    frames: (async function* () {
      for (let start = 0; start < 3_000; start += 100) {
        yield pcmFrame(start, start + 100);
      }
    })(),
  })) {
    updates.push(update);
  }
  const finals = updates.filter((update) => update.final === true);
  expect(finals.map((update) => [update.startMs, update.endMs])).toEqual([
    [0, 1500],
    [1500, 3000],
  ]);
  expect(calls.map((call) => call.timeOffset)).toContain(0);
  expect(calls.map((call) => call.timeOffset)).toContain(1.5);
  await instance.close?.();
  expect(releases.sort()).toEqual(["encoder", "joiner"]);
});

test("proxy resolver streams progress, cancels, verifies checksums, and caches", async () => {
  const bytes = new TextEncoder().encode("model-bytes");
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  const sha256 = [...new Uint8Array(digest)]
    .map((value) => value.toString(16).padStart(2, "0"))
    .join("");
  let requests = 0;
  let hangAbort: (() => void) | undefined;
  const fetchImpl = (async (_input: RequestInfo | URL, init?: RequestInit) => {
    requests += 1;
    if (init?.signal?.aborted === true) {
      throw new DOMException("aborted", "AbortError");
    }
    if (requests === 1) {
      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(bytes.slice(0, 5));
          controller.enqueue(bytes.slice(5));
          controller.close();
        },
      });
      return new Response(stream, {
        status: 200,
        headers: { "content-length": String(bytes.length) },
      });
    }
    if (requests === 2) {
      return new Response(bytes, {
        status: 200,
        headers: { "content-length": String(bytes.length) },
      });
    }
    return new Promise<Response>((_resolve, reject) => {
      hangAbort = () => reject(new DOMException("aborted", "AbortError"));
      init?.signal?.addEventListener("abort", () => {
        hangAbort?.();
      });
    });
  }) as unknown as typeof fetch;
  const resolver = createProxyAssetResolver("https://sap.test/", "test-model", {
    fetch: fetchImpl,
    cache: false,
  });
  const progress: Array<number> = [];
  const downloaded = await resolver.bytes!("model.bin", {
    expectedSha256: sha256,
    expectedSize: bytes.length,
    onProgress: (loaded, total) => {
      expect(total).toBe(bytes.length);
      progress.push(loaded);
    },
  });
  expect(new Uint8Array(downloaded)).toEqual(bytes);
  expect(progress.at(-1)).toBe(bytes.length);
  expect(requests).toBe(1);
  await expect(
    resolver.bytes!("model.bin", { expectedSha256: "0".repeat(64), cache: false }),
  ).rejects.toThrow("model asset checksum mismatch");

  const controller = new AbortController();
  const pending = resolver.bytes!("model.bin", {
    signal: controller.signal,
    cache: false,
  });
  await new Promise((resolve) => setTimeout(resolve, 0));
  controller.abort();
  await expect(pending).rejects.toThrow();

  // With Cache Storage injected, a second verified read is served without fetching again.
  const store = new Map<string, Response>();
  const fakeCaches = {
    async open() {
      return {
        async match(url: string) {
          const response = store.get(url);
          return response?.clone();
        },
        async put(url: string, response: Response) {
          store.set(url, response);
        },
        async delete(url: string) {
          return store.delete(url);
        },
      };
    },
  };
  const originalCaches = Object.getOwnPropertyDescriptor(globalThis, "caches");
  Object.defineProperty(globalThis, "caches", { configurable: true, value: fakeCaches });
  try {
    let cacheFetches = 0;
    const cachedResolver = createProxyAssetResolver("https://sap.test/", "cached-model", {
      fetch: (async () => {
        cacheFetches += 1;
        return new Response(bytes, {
          status: 200,
          headers: { "content-length": String(bytes.length) },
        });
      }) as unknown as typeof fetch,
      cacheName: "test-cache",
    });
    await cachedResolver.bytes!("model.bin", { expectedSha256: sha256 });
    const second = await cachedResolver.bytes!("model.bin", { expectedSha256: sha256 });
    expect(new Uint8Array(second)).toEqual(bytes);
    expect(cacheFetches).toBe(1);
  } finally {
    if (originalCaches === undefined) Reflect.deleteProperty(globalThis, "caches");
    else Object.defineProperty(globalThis, "caches", originalCaches);
  }
});

function sha256Of(bytes: Uint8Array): Promise<string> {
  return crypto.subtle.digest("SHA-256", bytes).then((digest) =>
    [...new Uint8Array(digest)].map((value) => value.toString(16).padStart(2, "0")).join(""),
  );
}

function modelEntry(
  id: string,
  files: ModelCatalogEntry["files"],
): ModelCatalogEntry {
  return {
    id,
    name: "Test Model",
    version: "test@v1",
    license: "Apache-2.0",
    attribution: "Test attribution",
    files,
  };
}

async function captureError(promise: Promise<unknown>): Promise<unknown> {
  return promise.then(
    () => undefined,
    (error) => error,
  );
}

function installFakeCaches(options: { failPut?: boolean } = {}): {
  store: Map<string, Response>;
  restore: () => void;
} {
  const store = new Map<string, Response>();
  const fakeCaches = {
    async open() {
      return {
        async match(key: string) {
          return store.get(key)?.clone();
        },
        async put(key: string, response: Response) {
          if (options.failPut === true) {
            throw new DOMException("quota exceeded", "QuotaExceededError");
          }
          store.set(key, response);
        },
        async delete(key: string) {
          return store.delete(key);
        },
      };
    },
  };
  const original = Object.getOwnPropertyDescriptor(globalThis, "caches");
  Object.defineProperty(globalThis, "caches", { configurable: true, value: fakeCaches });
  return {
    store,
    restore() {
      if (original === undefined) Reflect.deleteProperty(globalThis, "caches");
      else Object.defineProperty(globalThis, "caches", original);
    },
  };
}

test("SDK catalog is generated from JSON configs with pinned URLs and licence metadata", async () => {
  const sdkRoot = new URL("..", import.meta.url).pathname;
  const result = Bun.spawnSync(
    ["bun", "scripts/generate-model-catalog.mjs", "--check"],
    { cwd: sdkRoot, stdout: "pipe", stderr: "pipe" },
  );
  expect(result.exitCode).toBe(0);

  const manifest = JSON.parse(
    await Bun.file(new URL("../../../config/on-device-models.json", import.meta.url)).text(),
  ) as {
    models: Array<{
      id: string;
      name: string;
      version: string;
      languages: string[];
      detects_language: boolean;
      license: string;
      attribution: string;
      files: Array<{
        name: string;
        url: string;
        sha256: string;
        size_bytes: number;
        media_type: string;
      }>;
    }>;
  };
  const allowedHosts = new Set(["huggingface.co", "download.moonshine.ai"]);
  for (const model of manifest.models) {
    const entry = catalogModel(model.id);
    expect(entry).toBeDefined();
    expect(entry).toMatchObject({
      id: model.id,
      name: model.name,
      version: model.version,
      languages: model.languages,
      detectsLanguage: model.detects_language,
      license: model.license,
      attribution: model.attribution,
    });
    expect(
      entry!.files.map((file) => ({
        name: file.name,
        url: file.url,
        sha256: file.sha256,
        sizeBytes: file.sizeBytes,
        mediaType: file.mediaType,
      })),
    ).toEqual(
      model.files.map((file) => ({
        name: file.name,
        url: file.url,
        sha256: file.sha256,
        sizeBytes: file.size_bytes,
        mediaType: file.media_type,
      })),
    );
  }

  const tinyConfig = JSON.parse(
    await Bun.file(new URL("../../../config/tinyasr-models.json", import.meta.url)).text(),
  ) as {
    source: { model_repository: string; model_commit: string; license: string };
    shared: Array<{
      name: string;
      archive: string;
      url: string;
      sha256: string;
      size_bytes: number;
      runtime_sha256: string;
      runtime_size_bytes: number;
    }>;
    packs: Array<{
      id: string;
      file: string;
      archive: string;
      url: string;
      sha256: string;
      size_bytes: number;
      runtime_sha256: string;
      runtime_size_bytes: number;
      languages: string[];
    }>;
  };
  expect(tinyConfig.source.model_commit.startsWith("0b8ad96")).toBe(true);
  const tiny = catalogModel("tinyasr");
  expect(tiny).toBeDefined();
  expect(tiny!.version).toContain(tinyConfig.source.model_commit);
  expect(tiny!.files).toHaveLength(tinyConfig.shared.length + tinyConfig.packs.length);
  for (const artifact of [...tinyConfig.shared, ...tinyConfig.packs]) {
    const name = "name" in artifact ? artifact.name : artifact.file;
    const file = tiny!.files.find((entry) => entry.name === name);
    expect(file).toBeDefined();
    expect(file).toMatchObject({
      name,
      downloadName: artifact.archive,
      url: artifact.url,
      sha256: artifact.sha256,
      sizeBytes: artifact.size_bytes,
      compression: "gzip",
      runtimeSha256: artifact.runtime_sha256,
      runtimeSizeBytes: artifact.runtime_size_bytes,
    });
    expect(file!.url.startsWith(tinyConfig.source.model_repository)).toBe(true);
  }
  const silero = tiny!.files.find((file) => file.name === "silero_vad.onnx")!;
  expect(catalogAssetLicense(tiny!, silero)).toEqual({
    license: "MIT",
    attribution: "Silero VAD (MIT).",
  });
  const english = tiny!.files.find((file) => file.name === "en-ru-uk.tzf")!;
  expect(catalogAssetLicense(tiny!, english).license).toBe("Apache-2.0");
  expect(catalogAssetLicense(tiny!, english).attribution).toContain("YODAS v3");
  const pinnedEnglish = PINNED_MODEL_FILES["tinyasr"]!.find(
    (file) => file.name === "en-ru-uk.tzf",
  )!;
  expect(pinnedEnglish).toMatchObject({
    compression: "gzip",
    sha256: english.runtimeSha256,
    sizeBytes: english.runtimeSizeBytes,
    downloadName: "en-ru-uk.tzf.gz",
    downloadSha256: english.sha256,
    downloadSizeBytes: english.sizeBytes,
  });

  for (const entry of MODEL_CATALOG) {
    expect(entry.license.length).toBeGreaterThan(0);
    expect(entry.attribution.length).toBeGreaterThan(0);
    for (const file of entry.files) {
      const url = new URL(file.url);
      expect(url.protocol).toBe("https:");
      expect(allowedHosts.has(url.hostname)).toBe(true);
      expect(file.url).not.toMatch(/raw\.githubusercontent\.com|jsdelivr|(^|\/)(main|master)(\/|$)/i);
      expect(file.sha256).toMatch(/^[0-9a-f]{64}$/);
      expect(file.sizeBytes).toBeGreaterThan(0);
      if (url.hostname === "huggingface.co") {
        expect(url.pathname).toMatch(/^\/[^/]+\/[^/]+\/resolve\/[0-9a-f]{40}\//);
      }
    }
  }
});

test("direct resolver verifies compressed and unpacked tinyasr assets and caches", async () => {
  const raw = new TextEncoder().encode("unpacked tinyasr pack bytes");
  const gz = new Uint8Array(Bun.gzipSync(raw));
  const entry = modelEntry("test-gzip", [
    {
      name: "pack.tzf",
      downloadName: "pack.tzf.gz",
      url: "https://models.example/pack.tzf.gz",
      sha256: await sha256Of(gz),
      sizeBytes: gz.length,
      mediaType: "application/octet-stream",
      compression: "gzip",
      runtimeSha256: await sha256Of(raw),
      runtimeSizeBytes: raw.length,
    },
  ]);
  const fakeCaches = installFakeCaches();
  try {
    let requests = 0;
    const resolver = createDirectAssetResolver("test-gzip", {
      cacheName: "test-gzip-cache",
      catalog: [entry],
      fetch: (async () => {
        requests += 1;
        return new Response(gz, {
          status: 200,
          headers: { "content-length": String(gz.length) },
        });
      }) as unknown as typeof fetch,
    });
    expect(await resolver.url("pack.tzf")).toBe("https://models.example/pack.tzf.gz");
    expect(await resolver.url("pack.tzf.gz")).toBe("https://models.example/pack.tzf.gz");
    const progress: Array<[number, number | undefined]> = [];
    const bytes = new Uint8Array(
      await resolver.bytes!("pack.tzf", {
        onProgress: (loaded, total) => progress.push([loaded, total]),
      }),
    );
    expect(bytes).toEqual(raw);
    expect(progress.length).toBeGreaterThan(0);
    expect(progress.every(([, total]) => total === raw.length)).toBe(true);
    expect(progress.at(-1)).toEqual([raw.length, raw.length]);
    const cached = new Uint8Array(await resolver.bytes!("pack.tzf"));
    expect(cached).toEqual(raw);
    expect(requests).toBe(1);

    const badCompressed = modelEntry("bad-compressed", [
      { ...entry.files[0]!, sha256: "0".repeat(64) },
    ]);
    const compressedError = await captureError(
      createDirectAssetResolver("bad-compressed", {
        cache: false,
        catalog: [badCompressed],
        fetch: (async () => new Response(gz, { status: 200 })) as unknown as typeof fetch,
      }).bytes!("pack.tzf"),
    );
    expect(compressedError).toBeInstanceOf(ModelAssetError);
    expect((compressedError as ModelAssetError).code).toBe("checksum_mismatch");
    expect((compressedError as Error).message).toContain("model asset checksum mismatch");

    const badRuntime = modelEntry("bad-runtime", [
      { ...entry.files[0]!, runtimeSha256: "f".repeat(64) },
    ]);
    const unpackedError = await captureError(
      createDirectAssetResolver("bad-runtime", {
        cache: false,
        catalog: [badRuntime],
        fetch: (async () => new Response(gz, { status: 200 })) as unknown as typeof fetch,
      }).bytes!("pack.tzf"),
    );
    expect(unpackedError).toBeInstanceOf(ModelAssetError);
    expect((unpackedError as ModelAssetError).code).toBe("checksum_mismatch");
    expect((unpackedError as Error).message).toContain("unpacked checksum mismatch");
  } finally {
    fakeCaches.restore();
  }
});

test("direct resolver gives clear 404, hash, offline, and cancellation errors", async () => {
  const raw = new TextEncoder().encode("model bytes");
  const url = "https://models.example/model.bin";
  const entry = modelEntry("direct-test", [
    {
      name: "model.bin",
      url,
      sha256: await sha256Of(raw),
      sizeBytes: raw.length,
      mediaType: "application/octet-stream",
    },
  ]);

  const notFound = await captureError(
    createDirectAssetResolver("direct-test", {
      cache: false,
      catalog: [entry],
      fetch: (async () => new Response("missing", { status: 404 })) as unknown as typeof fetch,
    }).bytes!("model.bin"),
  );
  expect(notFound).toBeInstanceOf(ModelAssetError);
  expect(notFound).toMatchObject({ code: "not_found", status: 404 });
  expect((notFound as Error).message).toContain("not found (HTTP 404)");

  const tampered = raw.slice();
  tampered[0] = tampered[0]! ^ 0xff;
  const wrongHash = await captureError(
    createDirectAssetResolver("direct-test", {
      cache: false,
      catalog: [entry],
      fetch: (async () => new Response(tampered, { status: 200 })) as unknown as typeof fetch,
    }).bytes!("model.bin"),
  );
  expect(wrongHash).toBeInstanceOf(ModelAssetError);
  expect((wrongHash as ModelAssetError).code).toBe("checksum_mismatch");
  expect((wrongHash as Error).message).toContain("checksum mismatch");

  let oversizedCancelled = false;
  const oversizedStream = new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(new Uint8Array(raw.length + 16));
    },
    cancel() {
      oversizedCancelled = true;
    },
  });
  const oversized = await captureError(
    createDirectAssetResolver("direct-test", {
      cache: false,
      catalog: [entry],
      fetch: (async () => new Response(oversizedStream, { status: 200 })) as unknown as typeof fetch,
    }).bytes!("model.bin"),
  );
  expect(oversized).toBeInstanceOf(ModelAssetError);
  expect((oversized as ModelAssetError).code).toBe("size_mismatch");
  expect(oversizedCancelled).toBe(true);

  const originalNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  try {
    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: { onLine: false },
    });
    let offlineRequests = 0;
    const offline = await captureError(
      createDirectAssetResolver("direct-test", {
        cache: false,
        catalog: [entry],
        fetch: (async () => {
          offlineRequests += 1;
          return new Response(raw, { status: 200 });
        }) as unknown as typeof fetch,
      }).bytes!("model.bin"),
    );
    expect(offline).toBeInstanceOf(ModelAssetError);
    expect((offline as ModelAssetError).code).toBe("offline");
    expect((offline as Error).message).toContain("offline");
    expect(offlineRequests).toBe(0);

    const offlineCache = installFakeCaches();
    try {
      offlineCache.store.set(url, new Response(raw, { status: 200 }));
      let cachedFetchCount = 0;
      const cached = await createDirectAssetResolver("direct-test", {
        cacheName: "offline-cache",
        catalog: [entry],
        fetch: (async () => {
          cachedFetchCount += 1;
          return new Response(raw, { status: 200 });
        }) as unknown as typeof fetch,
      }).bytes!("model.bin");
      expect(new Uint8Array(cached)).toEqual(raw);
      expect(cachedFetchCount).toBe(0);
    } finally {
      offlineCache.restore();
    }
  } finally {
    if (originalNavigator === undefined) Reflect.deleteProperty(globalThis, "navigator");
    else Object.defineProperty(globalThis, "navigator", originalNavigator);
  }

  const controller = new AbortController();
  const pending = createDirectAssetResolver("direct-test", {
    cache: false,
    catalog: [entry],
    fetch: ((_input: RequestInfo | URL, init?: RequestInit) =>
      new Promise<Response>((_resolve, reject) => {
        init?.signal?.addEventListener("abort", () =>
          reject(new DOMException("aborted", "AbortError")),
        );
      })) as unknown as typeof fetch,
  }).bytes!("model.bin", { signal: controller.signal });
  await new Promise((resolve) => setTimeout(resolve, 0));
  controller.abort();
  const cancelled = await captureError(pending);
  expect((cancelled as { name?: string }).name).toBe("AbortError");
});

test("direct resolver retries 429 politely, recommends a mirror, and falls back to mirrors", async () => {
  const raw = new TextEncoder().encode("model bytes");
  const url = "https://models.example/model.bin";
  const entry = modelEntry("rate-test", [
    {
      name: "model.bin",
      url,
      sha256: await sha256Of(raw),
      sizeBytes: raw.length,
      mediaType: "application/octet-stream",
    },
  ]);
  const sleeps: number[] = [];
  let attempts = 0;
  const retryResolver = createDirectAssetResolver("rate-test", {
    cache: false,
    catalog: [entry],
    sleep: async (ms) => {
      sleeps.push(ms);
    },
    fetch: (async () => {
      attempts += 1;
      if (attempts === 1) {
        return new Response("slow down", {
          status: 429,
          headers: { "retry-after": "0" },
        });
      }
      return new Response(raw, { status: 200 });
    }) as unknown as typeof fetch,
  });
  expect(new Uint8Array(await retryResolver.bytes!("model.bin"))).toEqual(raw);
  expect(attempts).toBe(2);
  expect(sleeps).toEqual([0]);

  let exhaustedAttempts = 0;
  const exhaustedSleeps: number[] = [];
  const exhausted = await captureError(
    createDirectAssetResolver("rate-test", {
      cache: false,
      catalog: [entry],
      maxRetries: 2,
      retryDelayMs: 1000,
      sleep: async (ms) => {
        exhaustedSleeps.push(ms);
      },
      fetch: (async () => {
        exhaustedAttempts += 1;
        return new Response("slow down", {
          status: 429,
          headers: { "retry-after": "1" },
        });
      }) as unknown as typeof fetch,
    }).bytes!("model.bin"),
  );
  expect(exhausted).toBeInstanceOf(ModelAssetError);
  expect(exhausted).toMatchObject({ code: "rate_limited", status: 429 });
  expect((exhausted as Error).message).toContain("rate limited (HTTP 429)");
  expect((exhausted as Error).message).toContain("mirror");
  expect(exhaustedAttempts).toBe(3);
  expect(exhaustedSleeps).toEqual([1000, 1000]);

  const mirrorCalls: string[] = [];
  const mirrorResolver = createDirectAssetResolver("rate-test", {
    cache: false,
    catalog: [entry],
    baseUrl: ["https://bad-mirror.example/files", "https://good-mirror.example/files/{file}"],
    fetch: (async (input: RequestInfo | URL) => {
      mirrorCalls.push(String(input));
      if (String(input).startsWith("https://bad-mirror.example/")) {
        throw new TypeError("blocked host");
      }
      return new Response(raw, { status: 200 });
    }) as unknown as typeof fetch,
  });
  expect(new Uint8Array(await mirrorResolver.bytes!("model.bin"))).toEqual(raw);
  expect(mirrorCalls).toEqual([
    "https://bad-mirror.example/files/model.bin",
    "https://good-mirror.example/files/model.bin",
  ]);

  const fallbackCalls: string[] = [];
  const fallbackResolver = createDirectAssetResolver("rate-test", {
    cache: false,
    catalog: [entry],
    mirrors: ["https://mirror.example/files"],
    fetch: (async (input: RequestInfo | URL) => {
      fallbackCalls.push(String(input));
      if (String(input) === url) return new Response("missing", { status: 404 });
      return new Response(raw, { status: 200 });
    }) as unknown as typeof fetch,
  });
  expect(new Uint8Array(await fallbackResolver.bytes!("model.bin"))).toEqual(raw);
  expect(fallbackCalls).toEqual([url, "https://mirror.example/files/model.bin"]);
});

test("direct resolver applies custom mirrors to every catalog model and file", async () => {
  for (const model of MODEL_CATALOG) {
    const resolver = createDirectAssetResolver(model.id, {
      baseUrl: "https://mirror.example/sap-models",
      cache: false,
      fetch: (async () => new Response("unused", { status: 500 })) as unknown as typeof fetch,
    });
    for (const file of model.files) {
      const downloadName = file.downloadName ?? file.name;
      const expected = `https://mirror.example/sap-models/${encodeURIComponent(downloadName)}`;
      expect(await resolver.url(file.name)).toBe(expected);
      if (file.downloadName !== undefined) {
        expect(await resolver.url(file.downloadName)).toBe(expected);
      }
    }
  }
});

test("direct resolver handles cache quota, no-network cache hits, and opt-in persistence", async () => {
  const raw = new TextEncoder().encode("model bytes");
  const url = "https://models.example/quota.bin";
  const entry = modelEntry("quota-test", [
    {
      name: "quota.bin",
      url,
      sha256: await sha256Of(raw),
      sizeBytes: raw.length,
      mediaType: "application/octet-stream",
    },
  ]);
  const quotaCache = installFakeCaches({ failPut: true });
  try {
    const bytes = await createDirectAssetResolver("quota-test", {
      cacheName: "quota-cache",
      catalog: [entry],
      fetch: (async () => new Response(raw, { status: 200 })) as unknown as typeof fetch,
    }).bytes!("quota.bin");
    expect(new Uint8Array(bytes)).toEqual(raw);
  } finally {
    quotaCache.restore();
  }

  const originalNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  let persistCalls = 0;
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: {
      onLine: true,
      storage: {
        persist: async () => {
          persistCalls += 1;
          return true;
        },
      },
    },
  });
  try {
    const baseOptions = {
      cache: false,
      catalog: [entry],
      fetch: (async () => new Response(raw, { status: 200 })) as unknown as typeof fetch,
    };
    await createDirectAssetResolver("quota-test", baseOptions).bytes!("quota.bin");
    expect(persistCalls).toBe(0);
    const persistent = createDirectAssetResolver("quota-test", {
      ...baseOptions,
      persist: true,
    });
    await persistent.bytes!("quota.bin");
    await persistent.bytes!("quota.bin");
    expect(persistCalls).toBe(1);
    expect(await requestPersistentModelStorage()).toBe(true);
    expect(persistCalls).toBe(2);
  } finally {
    if (originalNavigator === undefined) Reflect.deleteProperty(globalThis, "navigator");
    else Object.defineProperty(globalThis, "navigator", originalNavigator);
  }
});

test("direct downloads send no credentials or custom headers; proxy keeps authentication", async () => {
  const raw = new TextEncoder().encode("model bytes");
  const entry = modelEntry("credential-test", [
    {
      name: "model.bin",
      url: "https://models.example/model.bin",
      sha256: await sha256Of(raw),
      sizeBytes: raw.length,
      mediaType: "application/octet-stream",
    },
  ]);
  const directCalls: RequestInit[] = [];
  const direct = createDirectAssetResolver("credential-test", {
    cache: false,
    catalog: [entry],
    fetch: (async (_input: RequestInfo | URL, init?: RequestInit) => {
      directCalls.push(init ?? {});
      return new Response(raw, { status: 200 });
    }) as unknown as typeof fetch,
    credentials: { getAccessToken: async () => "secret-token" },
    headers: { Authorization: "Bearer secret-token", "X-Custom": "secret" },
  } as never);
  await direct.bytes!("model.bin");
  expect(directCalls).toHaveLength(1);
  expect(directCalls[0]).toMatchObject({ credentials: "omit", mode: "cors" });
  expect(directCalls[0]?.headers).toBeUndefined();
  expect(JSON.stringify(directCalls[0])).not.toContain("secret");

  const proxyCalls: Array<{ input: RequestInfo | URL; init?: RequestInit }> = [];
  const proxy = createProxyAssetResolver("https://sap.test/", "model-id", {
    cache: false,
    credentials: { getAccessToken: async () => "secret-token" },
    headers: { "X-Custom": "secret" },
    fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
      proxyCalls.push({ input, init });
      return new Response(raw, { status: 200 });
    }) as unknown as typeof fetch,
  });
  await proxy.bytes!("model.bin", {
    expectedSha256: await sha256Of(raw),
    expectedSize: raw.length,
  });
  expect(proxyCalls).toHaveLength(1);
  expect(String(proxyCalls[0]!.input)).toBe(
    "https://sap.test/v1/models/model-id/files/model.bin",
  );
  const headers = new Headers(proxyCalls[0]!.init?.headers);
  expect(headers.get("authorization")).toBe("Bearer secret-token");
  expect(headers.get("x-custom")).toBe("secret");

  const proxyNotFound = await captureError(
    createProxyAssetResolver("https://sap.test/", "model-id", {
      cache: false,
      fetch: (async () => new Response("missing", { status: 404 })) as unknown as typeof fetch,
    }).bytes!("model.bin"),
  );
  expect(proxyNotFound).toBeInstanceOf(Error);
  expect(proxyNotFound).not.toBeInstanceOf(ModelAssetError);
  expect((proxyNotFound as Error).name).toBe("Error");
  expect((proxyNotFound as Error).message).toBe(
    "model asset model-id/model.bin request failed with HTTP 404",
  );
});

test("automatic selection failure with no fallback surfaces the original load error", async () => {
  const only = {
    ...builtInModels()[0]!,
    id: "only-model",
    languages: ["en"],
    detectsLanguage: false,
    load: async (): Promise<LocalTranscriberInstance> => {
      throw new Error("boom");
    },
  };
  await expect(
    new LocalTranscriptionSession({
      registry: new LocalModelRegistry([only]),
      language: "en",
    }).load(),
  ).rejects.toThrow("boom");
});

test("custom local models load lazily without direct catalog entries", async () => {
  let loaded = 0;
  const custom: LocalModelDescriptor = {
    id: "custom-model",
    name: "Custom Model",
    languages: ["en"],
    detectsLanguage: false,
    license: "MIT",
    capabilities: { streaming: false },
    load: async () => {
      loaded += 1;
      return {
        async *transcribe() {
          yield { text: "custom", startMs: 0, endMs: 100, final: true };
        },
      };
    },
  };
  const session = new LocalTranscriptionSession({
    registry: new LocalModelRegistry([custom]),
    modelId: custom.id,
    language: "en",
  });
  await session.transcribeFrames(
    (async function* () {
      yield {
        samples: Float32Array.of(0.1),
        sampleRate: 16_000 as const,
        startMs: 0,
        endMs: 100,
        streamId: 0,
        channelIndex: 0,
      };
    })(),
  );
  expect(loaded).toBe(1);

  const usingAssets: LocalModelDescriptor = {
    ...custom,
    id: "custom-assets",
    load: async (context) => {
      await context.assets.url("asset.bin");
      throw new Error("unreachable");
    },
  };
  const fallback: LocalModelDescriptor = {
    ...custom,
    id: "cactus-whistle",
    load: async () => {
      throw new Error("fallback failed");
    },
  };
  await expect(
    new LocalTranscriptionSession({
      registry: new LocalModelRegistry([fallback, usingAssets]),
      modelId: usingAssets.id,
      language: "en",
    }).load(),
  ).rejects.toThrow("unknown direct-download model 'custom-assets'");
});
