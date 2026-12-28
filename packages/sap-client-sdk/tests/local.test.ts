import { expect, test } from "bun:test";
import {
  LocalModelRegistry,
  LocalTranscriptionSession,
  PINNED_MODEL_FILES,
  builtInModels,
  createProxyAssetResolver,
  detectWebGpuCapability,
  fromPcmStream,
  fromSegmentFunction,
  loadCactusWhistle,
  loadMoonshineModel,
  loadParakeetModel,
  type LocalModelAssetResolver,
  type LocalPcmFrame,
  type LocalTranscriptUpdate,
  type LocalTranscriberInstance,
  type ModelDownloadProgress,
} from "../src/local";

test("registry selects default models and stays on Whistle for unknown language", () => {
  const registry = new LocalModelRegistry();
  expect(registry.select({ language: "fr", profile: "fast" }).model.id).toBe("cactus-whistle");
  expect(registry.select({ language: "en", profile: "fast" }).model.id).toBe("moonshine-tiny");
  // Moonshine 0.1.6 only publishes English streaming assets, so Spanish stays on Whistle.
  expect(registry.select({ language: "es", profile: "fast" }).model.id).toBe("cactus-whistle");
  expect(registry.select({ profile: "fast" })).toMatchObject({
    model: { id: "cactus-whistle" },
    unknownLanguage: true,
  });
  expect(registry.select({ language: "en", profile: "high", hasWebGpu: true }).model.id).toBe(
    "parakeet-v3",
  );
  expect(registry.select({ language: "en", profile: "high", hasWebGpu: false }).model.id).toBe(
    "moonshine-small",
  );
  expect(registry.select({ modelId: "moonshine-small", language: "en" }).model.id).toBe(
    "moonshine-small",
  );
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
    const models = builtInModels().map((model) =>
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
  const models = builtInModels().map((model) => {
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
  const loadFailureModels = builtInModels().map((model) => {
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
    expect(files!.reduce((sum, file) => sum + file.sizeBytes, 0)).toBe(model.sizeBytes);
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
