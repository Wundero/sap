import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import {
  ModelAssetError,
  createDirectAssetResolver,
  type LocalModelAssetResolver,
} from "../src/local";
import {
  MODEL_CATALOG,
  catalogModel,
  type ModelCatalogEntry,
} from "../src/model-catalog";
import {
  PHONON_MODEL_ID,
  loadPhononSynthesizer,
  phononAssetLicenses,
  prefetchPhonon,
  type PhononRuntime,
  type PhononTtsHandle,
} from "../src/phonon";
import { MOONSHINE_MODEL_ID } from "../src/moonshine";
import {
  SpeechRegistry,
  builtInSpeechEngines,
  createSpeechRegistry,
  speechModelMetadata,
  type SpeechEngineDescriptor,
} from "../src/local-speech";
import {
  SpeechSynthesisError,
  type SpeechChunk,
  type SpeechSynthesizer,
} from "../src/speech";

const encoder = new TextEncoder();
const fixtureBytes: Record<string, Uint8Array> = {
  "config.json": encoder.encode('{"languages":["en"]}'),
  "tokenizer.json": encoder.encode('{"version":"fixture"}'),
  "default-voice.safetensors": encoder.encode("fixture-voice"),
  "model.q8.gguf": encoder.encode("fixture-weights-q8"),
};

async function sha256Of(bytes: Uint8Array): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  return [...new Uint8Array(digest)]
    .map((value) => value.toString(16).padStart(2, "0"))
    .join("");
}

async function fixtureEntry(overrides: Partial<ModelCatalogEntry> = {}): Promise<ModelCatalogEntry> {
  const files = await Promise.all(
    Object.entries(fixtureBytes).map(async ([name, bytes]) => ({
      name,
      url: `https://models.example/phonon/${name}`,
      sha256: await sha256Of(bytes),
      sizeBytes: bytes.length,
      mediaType: name.endsWith(".json") ? "application/json" : "application/octet-stream",
    })),
  );
  return {
    id: PHONON_MODEL_ID,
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
        name: "Default (provisional)",
        language: "en",
        file: "default-voice.safetensors",
        license: "Apache-2.0",
        attribution: "Fixture voice attribution",
        provisional: true,
      },
    ],
    files,
    ...overrides,
  };
}

function memoryAssets(bytesByFile: Record<string, Uint8Array> = fixtureBytes): LocalModelAssetResolver {
  return {
    async url(path) {
      return `memory://${path}`;
    },
    async bytes(path) {
      const bytes = bytesByFile[path];
      if (bytes === undefined) throw new Error(`missing fixture ${path}`);
      return Uint8Array.from(bytes).buffer;
    },
  };
}

interface FakeRuntimeCapture {
  loadOptions: Array<Record<string, unknown>>;
  streamed: Array<{ text: string; voice?: string }>;
  disposed: number;
}

function fakePhononRuntime(
  capture: FakeRuntimeCapture,
  options: { chunk?: Float32Array; gate?: Promise<void> } = {},
): PhononRuntime {
  const chunk = options.chunk ?? Float32Array.of(0.25, -0.25);
  return {
    PhononTTS: {
      async load(loadOptions) {
        capture.loadOptions.push(loadOptions);
        const handle: PhononTtsHandle = {
          sampleRate: 24_000,
          voices: ["default"],
          languages: ["en"],
          stream(text, streamOptions) {
            capture.streamed.push({
              text,
              ...(streamOptions?.voice === undefined ? {} : { voice: streamOptions.voice }),
            });
            return (async function* () {
              if (options.gate !== undefined) await options.gate;
              yield chunk;
            })();
          },
          dispose() {
            capture.disposed += 1;
          },
        };
        return handle;
      },
    },
  };
}

function captureRuntime(): FakeRuntimeCapture {
  return { loadOptions: [], streamed: [], disposed: 0 };
}

function fakeSynthesizer(
  chunks: SpeechChunk[] = [{ audio: Float32Array.of(0.1), sampleRate: 1000, text: "ok" }],
): SpeechSynthesizer {
  let closed = false;
  return {
    languages: ["en"],
    voices: [
      { id: "default", name: "Default", language: "en", license: "MIT" },
    ],
    sampleRate: 1000,
    async *stream() {
      if (closed) throw new SpeechSynthesisError("closed", { code: "closed" });
      for (const chunk of chunks) yield chunk;
    },
    async close() {
      closed = true;
    },
  };
}

function installFakeCaches(): {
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

test("TTS catalog is generated from config with pinned files and per-voice licences", async () => {
  const config = JSON.parse(
    readFileSync(new URL("../../../config/tts-models.json", import.meta.url), "utf8"),
  ) as {
    models: Array<{
      id: string;
      name: string;
      version: string;
      languages: string[];
      license: string;
      attribution: string;
      license_url?: string;
      provisional?: boolean;
      default_voice?: string;
      voices: Array<{
        id: string;
        name: string;
        language: string;
        file?: string;
        license: string;
        attribution: string;
        provisional?: boolean;
      }>;
      files: Array<{ name: string; url: string; sha256: string; size_bytes: number }>;
    }>;
  };
  const model = config.models.find((entry) => entry.id === PHONON_MODEL_ID)!;
  const entry = catalogModel(PHONON_MODEL_ID)!;
  expect(entry).toMatchObject({
    id: model.id,
    name: model.name,
    version: model.version,
    languages: model.languages,
    license: model.license,
    attribution: model.attribution,
    licenseUrl: model.license_url,
    provisional: true,
    defaultVoice: model.default_voice,
  });
  expect(entry.version).toContain("92741c5b07d085ff840e26fea8ce43110b87852f");
  expect(entry.files.map((file) => file.name)).toEqual(model.files.map((file) => file.name));
  expect(entry.files.map((file) => [file.sha256, file.sizeBytes])).toEqual(
    model.files.map((file) => [file.sha256, file.size_bytes]),
  );
  for (const voice of entry.voices ?? []) {
    expect(voice.license.length).toBeGreaterThan(0);
    expect(voice.attribution.length).toBeGreaterThan(0);
  }
  expect(entry.voices).toHaveLength(1);
  expect(entry.voices![0]).toMatchObject({
    id: "default",
    language: "en",
    file: "default-voice.safetensors",
    license: "Apache-2.0",
    provisional: true,
  });
  // Non-commercial Phonon models are never part of the catalog.
  expect(MODEL_CATALOG.filter((candidate) => candidate.id.startsWith("phonon"))).toHaveLength(1);
  expect(speechModelMetadata(PHONON_MODEL_ID)).toMatchObject({
    license: "Apache-2.0",
    provisional: true,
    voices: [{ id: "default", provisional: true }],
  });
  expect(phononAssetLicenses().every((item) => item.license === "Apache-2.0")).toBe(true);
});

test("registry selects by language, lets explicit models win, and fails fast", () => {
  const registry = new SpeechRegistry();
  expect(builtInSpeechEngines().map((engine) => engine.id)).toEqual([
    PHONON_MODEL_ID,
    MOONSHINE_MODEL_ID,
  ]);
  expect(registry.select({ language: "en" })).toMatchObject({
    model: { id: PHONON_MODEL_ID, license: "Apache-2.0", provisional: true },
    language: "en",
    voice: { id: "default", provisional: true },
    nonCommercial: false,
  });
  expect(registry.select({ language: "en-US" }).model.id).toBe(PHONON_MODEL_ID);
  for (const [language, voice] of [
    ["fr", "kokoro_ff_siwis"],
    ["es", "kokoro_ef_dora"],
    ["it", "kokoro_if_sara"],
    ["pt", "kokoro_pf_dora"],
  ] as const) {
    expect(registry.select({ language })).toMatchObject({
      model: { id: MOONSHINE_MODEL_ID, provisional: true },
      language,
      voice: { id: voice, provisional: true },
      nonCommercial: false,
    });
  }
  expect(() => registry.select({ language: "ja" })).toThrow(SpeechSynthesisError);
  expect(() => registry.select({ language: "ja" })).toThrow("no commercial speech engine supports");
  expect(() => registry.select({ model: PHONON_MODEL_ID, language: "fr" })).toThrow(
    "does not support language",
  );
  expect(() => registry.select({ model: MOONSHINE_MODEL_ID, language: "en" })).toThrow(
    "does not support language",
  );
  expect(() => registry.select({ model: "missing" })).toThrow("unknown speech model");
  expect(() => registry.select({ language: "en", voice: "missing" })).toThrow(
    "has no voice 'missing'",
  );

  let loaded = 0;
  let loadedContext: { language?: string; voice?: string } | undefined;
  let closed = 0;
  const custom: SpeechEngineDescriptor = {
    id: "custom-en",
    name: "Custom English",
    languages: ["en"],
    voices: [{ id: "c1", name: "C1", language: "en", license: "MIT" }],
    license: "MIT",
    priority: 200,
    load: async (context) => {
      loaded += 1;
      loadedContext = { language: context.language, voice: context.voice };
      const synth = fakeSynthesizer();
      return {
        ...synth,
        async close() {
          closed += 1;
          await synth.close();
        },
      };
    },
  };
  registry.register(custom);
  // Higher priority custom engine wins automatic selection; explicit model always wins.
  expect(registry.select({ language: "en" }).model.id).toBe("custom-en");
  expect(registry.select({ language: "en", model: PHONON_MODEL_ID }).model.id).toBe(
    PHONON_MODEL_ID,
  );
  expect(loaded).toBe(0);
});

test("registry loads lazily, caches, prefetches, and supports app-supplied engines", async () => {
  const prefetched: Array<{ language?: string; voice?: string; model: string }> = [];
  let prefetchCount = 0;
  const custom: SpeechEngineDescriptor = {
    id: "custom-fr",
    name: "Custom French",
    languages: ["fr"],
    voices: [{ id: "fr-voice", name: "French", language: "fr-FR", license: "MIT" }],
    license: "MIT",
    defaultVoice: "fr-voice",
    prefetch: async (context) => {
      prefetchCount += 1;
      prefetched.push({
        language: context.language,
        voice: context.voice,
        model: "custom-fr",
      });
    },
    load: async () => fakeSynthesizer(),
  };
  const registry = new SpeechRegistry([custom]);
  await registry.prefetchVoices({ language: "fr" });
  expect(prefetchCount).toBe(1);
  expect(prefetched).toEqual([{ language: "fr", voice: "fr-voice", model: "custom-fr" }]);

  let loads = 0;
  const synth = fakeSynthesizer();
  registry.registerSynthesizer(
    {
      id: "instance-eng",
      name: "Instance",
      languages: ["es"],
      voices: [{ id: "es-voice", name: "Spanish", language: "es", license: "MIT" }],
      license: "MIT",
    },
    () => {
      loads += 1;
      return synth;
    },
  );
  expect(loads).toBe(0);
  const first = await registry.load({ language: "es" });
  const second = await registry.load({ language: "es" });
  expect(first).toBe(second);
  expect(loads).toBe(1);
  let closed = 0;
  const originalClose = synth.close.bind(synth);
  synth.close = async () => {
    closed += 1;
    await originalClose();
  };
  await registry.close();
  expect(closed).toBe(1);
});

test("non-commercial engines are never auto-selected and require explicit opt-in", async () => {
  let loads = 0;
  const nc: SpeechEngineDescriptor = {
    id: "nc-fr",
    name: "NC French",
    languages: ["fr"],
    voices: [{ id: "nc-voice", name: "NC", language: "fr", license: "CC-BY-NC-4.0" }],
    license: "CC-BY-NC-4.0",
    load: async () => {
      loads += 1;
      return fakeSynthesizer();
    },
  };
  const registry = createSpeechRegistry([nc]);
  expect(() => registry.select({ language: "fr" })).toThrow("no commercial speech engine");
  expect(() => registry.select({ model: "nc-fr" })).toThrow("non-commercial licence");
  expect(loads).toBe(0);
  expect(registry.select({ model: "nc-fr", acceptNonCommercial: true })).toMatchObject({
    model: { id: "nc-fr" },
    nonCommercial: true,
  });
  await registry.load({ model: "nc-fr", acceptNonCommercial: true });
  expect(loads).toBe(1);
  await expect(registry.prefetchVoices({ model: "nc-fr" })).rejects.toMatchObject({
    code: "non_commercial_license",
  });

  const ncVoiceEngine: SpeechEngineDescriptor = {
    id: "nc-voice-engine",
    name: "MIT engine with NC voice",
    languages: ["de"],
    voices: [
      {
        id: "nc-de",
        name: "NC German",
        language: "de",
        license: "CC-BY-NC-4.0",
      },
    ],
    license: "MIT",
  };
  const voiceRegistry = createSpeechRegistry([ncVoiceEngine]);
  expect(() => voiceRegistry.select({ language: "de" })).toThrow(
    "no commercial speech engine supports",
  );
  expect(() => voiceRegistry.select({ model: "nc-voice-engine" })).toThrow(
    "non-commercial licence CC-BY-NC-4.0",
  );
  expect(
    voiceRegistry.select({ model: "nc-voice-engine", acceptNonCommercial: true }),
  ).toMatchObject({
    language: "de",
    voice: { id: "nc-de" },
    nonCommercial: true,
  });
});

test("explicit voice without a language derives its language", () => {
  const multilingual: SpeechEngineDescriptor = {
    id: "multi",
    name: "Multilingual",
    languages: ["en", "fr"],
    voices: [
      { id: "en-voice", name: "English", language: "en-US", license: "MIT" },
      { id: "fr-voice", name: "French", language: "fr-FR", license: "MIT" },
    ],
    license: "MIT",
  };
  const registry = createSpeechRegistry([multilingual]);
  expect(registry.select({ model: "multi", voice: "fr-voice" })).toMatchObject({
    language: "fr",
    voice: { id: "fr-voice" },
    nonCommercial: false,
  });
});

test("voice-only selection picks the engine that owns the voice", async () => {
  const builtIn = new SpeechRegistry();
  expect(builtIn.select({ voice: "kokoro_ff_siwis" })).toMatchObject({
    model: { id: MOONSHINE_MODEL_ID },
    language: "fr",
    voice: { id: "kokoro_ff_siwis" },
  });
  expect(builtIn.select({ voice: "default" })).toMatchObject({
    model: { id: PHONON_MODEL_ID },
    language: "en",
    voice: { id: "default" },
  });

  const loads: string[] = [];
  const engine = (id: string, voice: string): SpeechEngineDescriptor => ({
    id,
    name: id,
    languages: ["en"],
    voices: [{ id: voice, name: voice, language: "en", license: "MIT" }],
    license: "MIT",
    load: async () => {
      loads.push(id);
      return fakeSynthesizer();
    },
  });
  const registry = createSpeechRegistry([
    engine("first", "first-voice"),
    engine("second", "second-voice"),
  ]);
  expect(registry.select({ voice: "second-voice" }).model.id).toBe("second");
  await registry.load({ voice: "second-voice" });
  expect(loads).toEqual(["second"]);
  expect(() => registry.select({ voice: "missing" })).toThrow("has no voice 'missing'");
});

test("Phonon loader pins assets, defaults to CPU, cleans text, streams, and disposes", async () => {
  const entry = await fixtureEntry();
  const capture = captureRuntime();
  const synth = await loadPhononSynthesizer({
    catalog: [entry],
    assets: memoryAssets(),
    runtime: fakePhononRuntime(capture),
  });
  expect(synth.languages).toEqual(["en"]);
  expect(synth.voices).toEqual([
    {
      id: "default",
      name: "Default (provisional)",
      language: "en",
      license: "Apache-2.0",
      attribution: "Fixture voice attribution",
      provisional: true,
    },
  ]);
  expect(synth.sampleRate).toBe(24_000);
  expect(capture.loadOptions).toHaveLength(1);
  const loadOptions = capture.loadOptions[0]!;
  expect(loadOptions).toMatchObject({
    lang: "en",
    quant: "q8",
    cache: false,
    device: "cpu",
    voices: ["default"],
  });
  const model = loadOptions.model as {
    weights: { q8: string };
    tokenizer: string;
    config: string;
    voices: Record<string, string>;
    defaultVoice: string;
  };
  expect(model.weights.q8).toMatch(/^blob:/);
  expect(model.tokenizer).toMatch(/^blob:/);
  expect(model.config).toMatch(/^blob:/);
  expect(model.voices.default).toMatch(/^blob:/);
  expect(model.defaultVoice).toBe("default");

  const chunks: SpeechChunk[] = [];
  for await (const chunk of synth.stream(
    "## Hello [link](https://example.com) 😀. Second sentence.",
  )) {
    chunks.push(chunk);
  }
  expect(capture.streamed.map((item) => item.text)).toEqual(["Hello link.", "Second sentence."]);
  expect(capture.streamed.every((item) => item.voice === "default")).toBe(true);
  expect(chunks.map((chunk) => chunk.text)).toEqual(["Hello link.", "Second sentence."]);
  expect(chunks.map((chunk) => chunk.textId)).toEqual(["0", "1"]);
  expect(chunks[0]!.audio).toEqual(Float32Array.of(0.25, -0.25));
  expect(chunks[0]!.sampleRate).toBe(24_000);

  await synth.close();
  await synth.close();
  expect(capture.disposed).toBe(1);
  await expect(
    (async () => {
      for await (const _chunk of synth.stream("After close.")) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "closed" });
});

test("Phonon loader honors an explicit non-default voice for loading and streaming", async () => {
  const base = await fixtureEntry();
  const altBytes = encoder.encode("alt-voice");
  const altFile = {
    name: "alt-voice.safetensors",
    url: "https://models.example/phonon/alt-voice.safetensors",
    sha256: await sha256Of(altBytes),
    sizeBytes: altBytes.length,
    mediaType: "application/octet-stream",
  };
  const entry: ModelCatalogEntry = {
    ...base,
    voices: [
      ...(base.voices ?? []),
      {
        id: "alt",
        name: "Alt",
        language: "en",
        file: "alt-voice.safetensors",
        license: "Apache-2.0",
        attribution: "Alt attribution",
      },
    ],
    files: [...base.files, altFile],
  };
  const capture = captureRuntime();
  const synth = await loadPhononSynthesizer({
    catalog: [entry],
    assets: memoryAssets({ ...fixtureBytes, "alt-voice.safetensors": altBytes }),
    runtime: fakePhononRuntime(capture),
    voice: "alt",
  });
  expect((capture.loadOptions[0]!.model as { defaultVoice: string }).defaultVoice).toBe("alt");
  expect(capture.loadOptions[0]!.voices).toEqual(["default", "alt"]);
  for await (const _chunk of synth.stream("Hello.")) {
    // drain
  }
  expect(capture.streamed[0]?.voice).toBe("alt");
  await synth.close();
});

test("Phonon loader makes WebGPU explicit, validates language/voice, and verifies checksums", async () => {
  const entry = await fixtureEntry();
  const capture = captureRuntime();
  await loadPhononSynthesizer({
    catalog: [entry],
    assets: memoryAssets(),
    runtime: fakePhononRuntime(capture),
    device: "webgpu",
  });
  expect(capture.loadOptions[0]!.device).toBe("webgpu");

  await expect(
    loadPhononSynthesizer({
      catalog: [entry],
      assets: memoryAssets(),
      runtime: fakePhononRuntime(captureRuntime()),
      language: "fr",
    }),
  ).rejects.toMatchObject({ code: "unsupported_language" });
  await expect(
    loadPhononSynthesizer({
      catalog: [entry],
      assets: memoryAssets(),
      runtime: fakePhononRuntime(captureRuntime()),
      voice: "missing",
    }),
  ).rejects.toMatchObject({ code: "unsupported_voice" });

  const badEntry = await fixtureEntry({
    files: (await fixtureEntry()).files.map((file) =>
      file.name === "model.q8.gguf" ? { ...file, sha256: "0".repeat(64) } : file,
    ),
  });
  const mismatch = await loadPhononSynthesizer({
    catalog: [badEntry],
    assets: memoryAssets(),
    runtime: fakePhononRuntime(captureRuntime()),
  }).catch((error: unknown) => error);
  expect(mismatch).toBeInstanceOf(ModelAssetError);
  expect((mismatch as ModelAssetError).code).toBe("checksum_mismatch");

  // Test seam can skip checksums for locally provisioned fixtures.
  const unverified = await loadPhononSynthesizer({
    catalog: [badEntry],
    assets: memoryAssets(),
    runtime: fakePhononRuntime(captureRuntime()),
    validateChecksums: false,
  });
  await unverified.close();
});

test("Phonon loader starts the first sentence before the text stream finishes and honors cleanup config", async () => {
  const entry = await fixtureEntry();
  let releaseRest: (() => void) | undefined;
  const restGate = new Promise<void>((resolve) => {
    releaseRest = resolve;
  });
  const capture = captureRuntime();
  const synth = await loadPhononSynthesizer({
    catalog: [entry],
    assets: memoryAssets(),
    runtime: fakePhononRuntime(capture),
  });
  const input = (async function* () {
    yield "First sentence. ";
    await restGate;
    yield "Second sentence.";
  })();
  const iterator = synth.stream(input)[Symbol.asyncIterator]();
  const first = await iterator.next();
  expect(first.done).toBe(false);
  expect(first.value?.text).toBe("First sentence.");
  expect(capture.streamed.map((item) => item.text)).toEqual(["First sentence."]);
  releaseRest?.();
  const second = await iterator.next();
  expect(second.value?.text).toBe("Second sentence.");
  expect((await iterator.next()).done).toBe(true);
  await synth.close();

  const rawCapture = captureRuntime();
  const rawSynth = await loadPhononSynthesizer({
    catalog: [entry],
    assets: memoryAssets(),
    runtime: fakePhononRuntime(rawCapture),
  });
  for await (const _chunk of rawSynth.stream("**Bold** 😀. Next.", { cleanup: false })) {
    // drain
  }
  expect(rawCapture.streamed.map((item) => item.text)).toEqual(["**Bold** 😀.", "Next."]);
  await rawSynth.close();
});

test("Phonon prefetch caches verified files for offline loading without network", async () => {
  const entry = await fixtureEntry();
  const caches = installFakeCaches();
  const originalNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  try {
    const requestCounts = new Map<string, number>();
    const fetchImpl = (async (input: RequestInfo | URL) => {
      const url = String(input);
      requestCounts.set(url, (requestCounts.get(url) ?? 0) + 1);
      const name = url.split("/").pop()!;
      const bytes = fixtureBytes[name];
      if (bytes === undefined) return new Response("missing", { status: 404 });
      return new Response(bytes, {
        status: 200,
        headers: { "content-length": String(bytes.length) },
      });
    }) as unknown as typeof fetch;
    const resolver = createDirectAssetResolver(PHONON_MODEL_ID, {
      catalog: [entry],
      cacheName: "tts-offline-test",
      fetch: fetchImpl,
    });
    const progress: Array<{ filesLoaded: number; filesTotal: number; fraction?: number }> = [];
    await prefetchPhonon({
      catalog: [entry],
      assets: resolver,
      onDownloadProgress: (item) => progress.push(item),
    });
    expect(requestCounts.size).toBe(4);
    expect([...requestCounts.values()].every((count) => count === 1)).toBe(true);
    expect(progress.at(-1)).toMatchObject({ filesLoaded: 4, filesTotal: 4, fraction: 1 });

    // Simulate offline: cached files are reused and no fetch happens.
    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: { onLine: false },
    });
    let offlineFetches = 0;
    const offlineResolver = createDirectAssetResolver(PHONON_MODEL_ID, {
      catalog: [entry],
      cacheName: "tts-offline-test",
      fetch: (async () => {
        offlineFetches += 1;
        throw new TypeError("network unavailable");
      }) as unknown as typeof fetch,
    });
    await prefetchPhonon({ catalog: [entry], assets: offlineResolver });
    const capture = captureRuntime();
    const synth = await loadPhononSynthesizer({
      catalog: [entry],
      assets: offlineResolver,
      runtime: fakePhononRuntime(capture),
    });
    const chunks: SpeechChunk[] = [];
    for await (const chunk of synth.stream("Offline sentence.")) chunks.push(chunk);
    expect(offlineFetches).toBe(0);
    expect(chunks[0]?.text).toBe("Offline sentence.");
    await synth.close();
    expect(requestCounts.size).toBe(4);
  } finally {
    if (originalNavigator === undefined) Reflect.deleteProperty(globalThis, "navigator");
    else Object.defineProperty(globalThis, "navigator", originalNavigator);
    caches.restore();
  }
});

test("Phonon prefetch validates language and voice", async () => {
  const entry = await fixtureEntry();
  await expect(
    prefetchPhonon({ catalog: [entry], assets: memoryAssets(), language: "fr" }),
  ).rejects.toMatchObject({ code: "unsupported_language" });
  await expect(
    prefetchPhonon({ catalog: [entry], assets: memoryAssets(), voice: "missing" }),
  ).rejects.toMatchObject({ code: "unsupported_voice" });
});

test("/local export stays free of server code and adapters", async () => {
  const packageJson = JSON.parse(
    readFileSync(new URL("../package.json", import.meta.url), "utf8"),
  ) as { exports: Record<string, { types?: string; import?: string } | string> };
  expect(packageJson.exports["./local"]).toBeDefined();
  expect(packageJson.exports["./local"]).toMatchObject({
    import: "./dist/local-entry.js",
  });
  const result = await Bun.build({
    entrypoints: [new URL("../src/local-entry.ts", import.meta.url).pathname],
    target: "browser",
    write: false,
  });
  expect(result.success).toBe(true);
  const bundle = await result.outputs[0]!.text();
  expect(bundle).toContain("SpeechRegistry");
  expect(bundle).toContain("loadPhononSynthesizer");
  expect(bundle).toContain("loadMoonshineSynthesizer");
  for (const forbidden of [
    "createServerSynthesizer",
    "SdkTransport",
    "SdkRequestError",
    "/v1/tts/stream",
    "speechSynthesis",
    "ReliableAudioRecorder",
  ]) {
    expect(bundle).not.toContain(forbidden);
  }
  const rootModule = await import("../src/index");
  expect(typeof rootModule.createServerSynthesizer).toBe("function");
  expect(typeof rootModule.createBrowserSpeechSynthesizer).toBe("function");
  expect(rootModule.BROWSER_SPEECH_PRIVACY_CAVEAT).toContain("network");
});
