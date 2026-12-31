import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  ModelAssetError,
  createDirectAssetResolver,
  type LocalModelAssetResolver,
} from "../src/local";
import {
  catalogModel,
  type ModelCatalogAsset,
  type ModelCatalogEntry,
  type ModelCatalogVoice,
} from "../src/model-catalog";
import {
  MOONSHINE_MODEL_ID,
  loadMoonshineSynthesizer,
  moonshineAssetLicenses,
  prefetchMoonshine,
  type MoonshineRuntime,
  type MoonshineTextToSpeech,
} from "../src/moonshine";
import {
  SpeechRegistry,
  builtInSpeechEngines,
  speechModelMetadata,
} from "../src/local-speech";
import { PHONON_MODEL_ID } from "../src/phonon";
import {
  SpeechSynthesisError,
  type SpeechChunk,
  type SpeechSynthesizer,
} from "../src/speech";

const encoder = new TextEncoder();
const fixtureBytes: Record<string, Uint8Array> = {
  "kokoro/config.json": encoder.encode('{"model":"fixture"}'),
  "kokoro/prosody.model.ort": encoder.encode("prosody-model"),
  "kokoro/prosody.weights.ort": encoder.encode("prosody-weights"),
  "kokoro/decoder.model.ort": encoder.encode("decoder-model"),
  "kokoro/decoder.weights.ort": encoder.encode("decoder-weights"),
  "fr/dict.tsv": encoder.encode("bonjour\tbɔ̃ʒuʁ"),
  "fr/adj.csv": encoder.encode("form,tags\nbon,"),
  "it/dict.tsv": encoder.encode("ciao\ttʃao"),
  "pt_br/dict.tsv": encoder.encode("olá\to.ˈla"),
  "kokoro/voices/ff_siwis.kokorovoice": encoder.encode("voice-fr"),
  "kokoro/voices/ef_dora.kokorovoice": encoder.encode("voice-es"),
  "kokoro/voices/if_sara.kokorovoice": encoder.encode("voice-it"),
  "kokoro/voices/pf_dora.kokorovoice": encoder.encode("voice-pt"),
};

const sharedFiles = [
  "kokoro/config.json",
  "kokoro/prosody.model.ort",
  "kokoro/prosody.weights.ort",
  "kokoro/decoder.model.ort",
  "kokoro/decoder.weights.ort",
];
const frenchFiles = ["fr/dict.tsv", "fr/adj.csv"];
const frenchNeeded = [
  ...sharedFiles,
  ...frenchFiles,
  "kokoro/voices/ff_siwis.kokorovoice",
];

async function sha256Of(bytes: Uint8Array): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  return [...new Uint8Array(digest)]
    .map((value) => value.toString(16).padStart(2, "0"))
    .join("");
}

async function fixtureEntry(): Promise<ModelCatalogEntry> {
  const file = async (
    name: string,
    role: string,
    language: string | undefined,
  ): Promise<ModelCatalogAsset> => {
    const bytes = fixtureBytes[name]!;
    return {
      name,
      url: `https://models.example/moonshine/${name}`,
      sha256: await sha256Of(bytes),
      sizeBytes: bytes.length,
      mediaType: name.endsWith(".json") ? "application/json" : "application/octet-stream",
      role,
      ...(language === undefined ? {} : { language }),
      license: "Apache-2.0",
      attribution: `Fixture ${name}`,
      source: "https://models.example/source",
    };
  };
  const voices: ModelCatalogVoice[] = [
    {
      id: "kokoro_ff_siwis",
      name: "French",
      language: "fr",
      file: "kokoro/voices/ff_siwis.kokorovoice",
      license: "Apache-2.0",
      attribution: "French voice attribution",
      source: "https://models.example/voices#french",
      provisional: true,
    },
    {
      id: "kokoro_ef_dora",
      name: "Spanish",
      language: "es",
      file: "kokoro/voices/ef_dora.kokorovoice",
      license: "Apache-2.0",
      attribution: "Spanish voice attribution",
      source: "https://models.example/voices#spanish",
      provisional: true,
    },
    {
      id: "kokoro_if_sara",
      name: "Italian",
      language: "it",
      file: "kokoro/voices/if_sara.kokorovoice",
      license: "Apache-2.0",
      attribution: "Italian voice attribution",
      source: "https://models.example/voices#italian",
      provisional: true,
    },
    {
      id: "kokoro_pf_dora",
      name: "Portuguese",
      language: "pt",
      file: "kokoro/voices/pf_dora.kokorovoice",
      license: "Apache-2.0",
      attribution: "Portuguese voice attribution",
      source: "https://models.example/voices#portuguese",
      provisional: true,
    },
  ];
  return {
    id: MOONSHINE_MODEL_ID,
    name: "Moonshine fixture",
    version: "moonshine@v1",
    languages: ["fr", "es", "it", "pt"],
    license: "Apache-2.0",
    attribution: "Fixture attribution",
    source: "https://models.example/source",
    provisional: true,
    voices,
    files: [
      ...(await Promise.all(sharedFiles.map((name) => file(name, "model", undefined)))),
      ...(await Promise.all(frenchFiles.map((name) => file(name, "pronunciation", "fr")))),
      await file("it/dict.tsv", "pronunciation", "it"),
      await file("pt_br/dict.tsv", "pronunciation", "pt"),
      await file("kokoro/voices/ff_siwis.kokorovoice", "voice", "fr"),
      await file("kokoro/voices/ef_dora.kokorovoice", "voice", "es"),
      await file("kokoro/voices/if_sara.kokorovoice", "voice", "it"),
      await file("kokoro/voices/pf_dora.kokorovoice", "voice", "pt"),
    ],
  };
}

function memoryAssets(
  bytesByFile: Record<string, Uint8Array> = fixtureBytes,
): LocalModelAssetResolver {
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

interface FakeInstance {
  language?: string;
  voice?: string;
  assets?: Map<string, Uint8Array>;
  loaded: number;
  closed: number;
  synthesized: string[];
}

interface FakeRuntimeCapture {
  instances: FakeInstance[];
}

function fakeMoonshineRuntime(
  capture: FakeRuntimeCapture,
  options: {
    failLoad?: boolean;
    synthesize?: (text: string) => { audio: Float32Array; sampleRate: number };
    disposeError?: boolean;
  } = {},
): MoonshineRuntime {
  return {
    TextToSpeech: class implements MoonshineTextToSpeech {
      private readonly record: FakeInstance = {
        loaded: 0,
        closed: 0,
        synthesized: [],
      };

      public constructor() {
        capture.instances.push(this.record);
      }

      public language(code: string): this {
        this.record.language = code;
        return this;
      }

      public voice(id: string): this {
        this.record.voice = id;
        return this;
      }

      public assets(assets: Map<string, Uint8Array>): this {
        this.record.assets = assets;
        return this;
      }

      public async load(): Promise<this> {
        if (options.failLoad === true) throw new Error("load failed");
        this.record.loaded += 1;
        return this;
      }

      public synthesize(text: string): { audio: Float32Array; sampleRate: number } {
        this.record.synthesized.push(text);
        return options.synthesize?.(text) ?? { audio: Float32Array.of(0.25, -0.25), sampleRate: 24_000 };
      }

      public close(): void {
        this.record.closed += 1;
        if (options.disposeError === true) throw new Error("close failed");
      }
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

test("Moonshine catalog records licences, sources, and provisional defaults for approved languages only", () => {
  const config = JSON.parse(
    readFileSync(new URL("../../../config/tts-models.json", import.meta.url), "utf8"),
  ) as {
    models: Array<{
      id: string;
      version: string;
      languages: string[];
      license: string;
      attribution: string;
      source: string;
      provisional?: boolean;
      voices: Array<{ id: string; language: string; license: string; attribution: string; source: string; provisional?: boolean }>;
      files: Array<{ name: string; role?: string; language?: string; license?: string; source?: string }>;
    }>;
  };
  const model = config.models.find((entry) => entry.id === MOONSHINE_MODEL_ID)!;
  const entry = catalogModel(MOONSHINE_MODEL_ID)!;
  expect(entry).toBeDefined();
  expect(entry.languages).toEqual(["fr", "es", "it", "pt"]);
  expect(entry.version).toContain("e318117203f245fda2ca0142db6b8c057d86671c");
  expect(entry.version).toContain("moonshine-wasm@0.1.6");
  expect(entry).toMatchObject({
    id: model.id,
    version: model.version,
    languages: model.languages,
    license: model.license,
    attribution: model.attribution,
    source: model.source,
    provisional: true,
  });
  expect(entry.languages).not.toContain("en");
  expect(entry.languages).not.toContain("ja");
  expect(entry.languages).not.toContain("zh");
  expect(entry.languages).not.toContain("hi");
  expect(entry.voices?.map((voice) => [voice.id, voice.language, voice.provisional])).toEqual([
    ["kokoro_ff_siwis", "fr", true],
    ["kokoro_ef_dora", "es", true],
    ["kokoro_if_sara", "it", true],
    ["kokoro_pf_dora", "pt", true],
  ]);
  expect(entry.voices?.find((voice) => voice.id === "kokoro_ff_siwis")?.attribution).toContain(
    "SIWIS",
  );
  expect(entry.voices?.find((voice) => voice.id === "kokoro_ff_siwis")?.attribution).toContain(
    "CC BY 4.0",
  );
  const pronunciation = entry.files.filter((file) => file.role === "pronunciation");
  expect(pronunciation.map((file) => file.name).sort()).toEqual(
    [
      "fr/adj.csv",
      "fr/adv.csv",
      "fr/conj.csv",
      "fr/det.csv",
      "fr/dict.tsv",
      "fr/noun.csv",
      "fr/prep.csv",
      "fr/pron.csv",
      "fr/verb.csv",
      "it/dict.tsv",
      "pt_br/dict.tsv",
    ].sort(),
  );
  for (const file of pronunciation) {
    expect(["Apache-2.0", "MIT"]).toContain(file.license);
    expect(file.attribution.length).toBeGreaterThan(0);
    expect(file.source?.length ?? 0).toBeGreaterThan(0);
    expect(file.language).toBeDefined();
  }
  expect(entry.files.find((file) => file.name === "fr/dict.tsv")?.license).toBe("MIT");
  expect(entry.files.find((file) => file.name === "fr/dict.tsv")?.source).toContain("ipa-dict");
  expect(entry.files.find((file) => file.name === "fr/adj.csv")?.source).toContain(
    "French-Dictionary",
  );
  expect(entry.files.find((file) => file.name === "it/dict.tsv")?.license).toBe("Apache-2.0");
  expect(entry.files.find((file) => file.name === "it/dict.tsv")?.source).toContain("wikipron");
  expect(entry.files.find((file) => file.name === "pt_br/dict.tsv")?.license).toBe("MIT");
  expect(entry.files.find((file) => file.name === "pt_br/dict.tsv")?.source).toContain(
    "ipa-dict",
  );
  expect(entry.files.some((file) => file.language === "es" && file.role === "pronunciation")).toBe(false);

  // Any offered TTS entry without a recorded licence, attribution, or source fails this check.
  const offeredEntries = builtInSpeechEngines().map((engine) => catalogModel(engine.id)!);
  expect(offeredEntries.length).toBeGreaterThanOrEqual(2);
  for (const offered of offeredEntries) {
    expect(offered.license).toBeTruthy();
    expect(offered.attribution).toBeTruthy();
    expect(offered.source).toBeTruthy();
    expect(["Apache-2.0", "MIT"]).toContain(offered.license);
    expect(offered.voices?.length ?? 0).toBeGreaterThan(0);
    for (const voice of offered.voices ?? []) {
      expect(voice.license).toBeTruthy();
      expect(voice.attribution).toBeTruthy();
      expect(voice.source).toBeTruthy();
      expect(["Apache-2.0", "MIT"]).toContain(voice.license);
    }
    for (const file of offered.files) {
      expect(file.license ?? offered.license).toBeTruthy();
      expect(file.attribution ?? offered.attribution).toBeTruthy();
      expect(file.source ?? offered.source).toBeTruthy();
      expect(["Apache-2.0", "MIT"]).toContain(file.license ?? offered.license);
      expect(file.sha256).toMatch(/^[0-9a-f]{64}$/);
      expect(new URL(file.url).protocol).toBe("https:");
    }
  }

  const licenses = moonshineAssetLicenses();
  expect(licenses).toHaveLength(entry.files.length);
  expect(
    licenses.every((item) => item.license && item.attribution && item.source && item.licenseUrl),
  ).toBe(true);
  const frenchDictionaryLicense = licenses.find((item) => item.file === "fr/dict.tsv")!;
  expect(frenchDictionaryLicense.license).toBe("MIT");
  expect(frenchDictionaryLicense.licenseUrl).toContain("opensource.org");
  const frenchVoiceLicense = licenses.find(
    (item) => item.file === "kokoro/voices/ff_siwis.kokorovoice",
  )!;
  expect(frenchVoiceLicense.license).toBe("Apache-2.0");
  expect(frenchVoiceLicense.licenseUrl).toContain("apache.org");
  expect(frenchVoiceLicense.attribution).toContain("CC BY 4.0");
  expect(speechModelMetadata(MOONSHINE_MODEL_ID)).toMatchObject({
    license: "Apache-2.0",
    provisional: true,
    source: entry.source,
    voices: [
      { id: "kokoro_ff_siwis", provisional: true },
      { id: "kokoro_ef_dora", provisional: true },
      { id: "kokoro_if_sara", provisional: true },
      { id: "kokoro_pf_dora", provisional: true },
    ],
  });
  const engines = builtInSpeechEngines();
  const moonshineEngine = engines.find((engine) => engine.id === MOONSHINE_MODEL_ID)!;
  expect(moonshineEngine).toMatchObject({
    languages: ["fr", "es", "it", "pt"],
    license: "Apache-2.0",
    provisional: true,
    nonCommercial: false,
  });
  expect(moonshineEngine.voices.every((voice) => voice.license && voice.attribution && voice.provisional)).toBe(
    true,
  );
});

test("registry selects Moonshine for approved languages, Phonon for English, and never switches silently", () => {
  const registry = new SpeechRegistry();
  expect(registry.select({ language: "en" }).model.id).toBe(PHONON_MODEL_ID);
  for (const [language, voice] of [
    ["fr", "kokoro_ff_siwis"],
    ["fr-FR", "kokoro_ff_siwis"],
    ["es", "kokoro_ef_dora"],
    ["es-MX", "kokoro_ef_dora"],
    ["it", "kokoro_if_sara"],
    ["pt", "kokoro_pf_dora"],
    ["pt-BR", "kokoro_pf_dora"],
  ] as const) {
    expect(registry.select({ language })).toMatchObject({
      model: { id: MOONSHINE_MODEL_ID, provisional: true },
      language: language.split("-")[0],
      voice: { id: voice, provisional: true },
      nonCommercial: false,
    });
  }
  expect(registry.select({ model: MOONSHINE_MODEL_ID })).toMatchObject({
    language: "fr",
    voice: { id: "kokoro_ff_siwis" },
  });
  expect(
    registry.select({ model: MOONSHINE_MODEL_ID, voice: "kokoro_ef_dora" }),
  ).toMatchObject({
    language: "es",
    voice: { id: "kokoro_ef_dora" },
  });
  expect(() => registry.select({ language: "en", model: MOONSHINE_MODEL_ID })).toThrow(
    "does not support language",
  );
  expect(() => registry.select({ language: "fr", model: PHONON_MODEL_ID })).toThrow(
    "does not support language",
  );
  expect(() =>
    registry.select({ language: "fr", model: MOONSHINE_MODEL_ID, voice: "kokoro_ef_dora" }),
  ).toThrow("speaks 'es'");
  expect(() =>
    registry.select({ language: "fr", model: MOONSHINE_MODEL_ID, voice: "missing" }),
  ).toThrow("has no voice 'missing'");
  expect(() => registry.select({ language: "de" })).toThrow("no commercial speech engine supports");
  expect(() => registry.select({ language: "ja" })).toThrow("no commercial speech engine supports");
});

test("Moonshine loader verifies pinned files, streams sentences, and disposes the runtime", async () => {
  const entry = await fixtureEntry();
  const capture: FakeRuntimeCapture = { instances: [] };
  const synth = await loadMoonshineSynthesizer({
    catalog: [entry],
    assets: memoryAssets(),
    runtime: fakeMoonshineRuntime(capture),
    language: "fr",
  });
  expect(synth).toMatchObject({
    modelId: MOONSHINE_MODEL_ID,
    license: "Apache-2.0",
    attribution: "Fixture attribution",
    provisional: true,
    defaultVoice: "kokoro_ff_siwis",
    languages: ["fr", "es", "it", "pt"],
    sampleRate: 24_000,
  });
  expect(synth.voices.map((voice) => voice.id)).toEqual([
    "kokoro_ff_siwis",
    "kokoro_ef_dora",
    "kokoro_if_sara",
    "kokoro_pf_dora",
  ]);
  expect(capture.instances).toHaveLength(1);
  const instance = capture.instances[0]!;
  expect(instance.language).toBe("fr");
  expect(instance.voice).toBe("kokoro_ff_siwis");
  expect(instance.loaded).toBe(1);
  expect(instance.closed).toBe(0);
  expect([...instance.assets!.keys()]).toEqual(frenchNeeded);
  expect(instance.assets!.get("fr/dict.tsv")).toEqual(fixtureBytes["fr/dict.tsv"]);
  expect(instance.assets!.has("kokoro/voices/ef_dora.kokorovoice")).toBe(false);

  const chunks: SpeechChunk[] = [];
  for await (const chunk of synth.stream(
    "## Bonjour [lien](https://example.com) 😀. Deuxième phrase.",
  )) {
    chunks.push(chunk);
  }
  expect(instance.synthesized).toEqual(["Bonjour lien.", "Deuxième phrase."]);
  expect(chunks.map((chunk) => chunk.text)).toEqual(["Bonjour lien.", "Deuxième phrase."]);
  expect(chunks.map((chunk) => chunk.textId)).toEqual(["0", "1"]);
  expect(chunks[0]!.audio).toEqual(Float32Array.of(0.25, -0.25));
  expect(chunks[0]!.sampleRate).toBe(24_000);

  await synth.close();
  await synth.close();
  expect(instance.closed).toBe(1);
  await expect(
    (async () => {
      for await (const _chunk of synth.stream("Après fermeture.")) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "closed" });
});

test("Moonshine loader supports explicit voices, cleanup settings, cancellation, and error cleanup", async () => {
  const entry = await fixtureEntry();
  const capture: FakeRuntimeCapture = { instances: [] };
  const synth = await loadMoonshineSynthesizer({
    catalog: [entry],
    assets: memoryAssets(),
    runtime: fakeMoonshineRuntime(capture),
    language: "es",
  });
  expect(capture.instances[0]!.assets!.has("fr/dict.tsv")).toBe(false);
  expect(capture.instances[0]!.assets!.has("kokoro/voices/ef_dora.kokorovoice")).toBe(true);
  for await (const _chunk of synth.stream("**Hola** 😀. Adiós.", { cleanup: false })) {
    // drain
  }
  expect(capture.instances[0]!.synthesized).toEqual(["**Hola** 😀.", "Adiós."]);
  await synth.close();

  const abortCapture: FakeRuntimeCapture = { instances: [] };
  const abortSynth = await loadMoonshineSynthesizer({
    catalog: [entry],
    assets: memoryAssets(),
    runtime: fakeMoonshineRuntime(abortCapture),
    language: "fr",
  });
  const controller = new AbortController();
  const iterator = abortSynth.stream("Première phrase. Deuxième phrase.", {
    signal: controller.signal,
  })[Symbol.asyncIterator]();
  const first = await iterator.next();
  expect(first.value?.text).toBe("Première phrase.");
  controller.abort();
  await expect(iterator.next()).rejects.toMatchObject({ name: "AbortError" });
  // close during an active stream also stops further sentences
  const closeCapture: FakeRuntimeCapture = { instances: [] };
  const closeSynth = await loadMoonshineSynthesizer({
    catalog: [entry],
    assets: memoryAssets(),
    runtime: fakeMoonshineRuntime(closeCapture),
    language: "fr",
  });
  const closeIterator = closeSynth.stream("Une. Deux.", {
    cleanup: false,
  })[Symbol.asyncIterator]();
  expect((await closeIterator.next()).value?.text).toBe("Une.");
  await closeSynth.close();
  await expect(closeIterator.next()).rejects.toMatchObject({ code: "closed" });
  await abortSynth.close();

  await expect(
    loadMoonshineSynthesizer({
      catalog: [entry],
      assets: memoryAssets(),
      runtime: fakeMoonshineRuntime(capture),
      language: "en",
    }),
  ).rejects.toMatchObject({ code: "unsupported_language" });
  await expect(
    loadMoonshineSynthesizer({
      catalog: [entry],
      assets: memoryAssets(),
      runtime: fakeMoonshineRuntime(capture),
      language: "fr",
      voice: "kokoro_ef_dora",
    }),
  ).rejects.toMatchObject({ code: "unsupported_voice" });
  await expect(
    loadMoonshineSynthesizer({
      catalog: [entry],
      assets: memoryAssets(),
      runtime: fakeMoonshineRuntime(capture),
      language: "fr",
      voice: "missing",
    }),
  ).rejects.toMatchObject({ code: "unsupported_voice" });

  const loadFailCapture: FakeRuntimeCapture = { instances: [] };
  await expect(
    loadMoonshineSynthesizer({
      catalog: [entry],
      assets: memoryAssets(),
      runtime: fakeMoonshineRuntime(loadFailCapture, { failLoad: true }),
      language: "fr",
    }),
  ).rejects.toThrow("load failed");
  expect(loadFailCapture.instances[0]!.closed).toBe(1);

  const synthFailCapture: FakeRuntimeCapture = { instances: [] };
  const failing = await loadMoonshineSynthesizer({
    catalog: [entry],
    assets: memoryAssets(),
    runtime: fakeMoonshineRuntime(synthFailCapture, {
      synthesize: () => {
        throw new Error("inference failed");
      },
    }),
    language: "fr",
  });
  await expect(
    (async () => {
      for await (const _chunk of failing.stream("Bonjour.")) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "synthesis_failed" });
  await failing.close();
});

test("Moonshine loader prefers the runtime worker host and handles close during worker synthesis", async () => {
  const entry = await fixtureEntry();
  const capture = {
    constructors: 0,
    closed: 0,
    workerTexts: [] as string[],
    mainTexts: [] as string[],
  };
  let release: (() => void) | undefined;
  const gate = new Promise<void>((resolveGate) => {
    release = resolveGate;
  });
  const runtime: MoonshineRuntime = {
    TextToSpeech: class implements MoonshineTextToSpeech {
      public workerHost = {
        synthesize: async (text: string) => {
          capture.workerTexts.push(text);
          if (text === "Deux.") await gate;
          return { audio: Float32Array.of(0.5), sampleRate: 22_050 };
        },
      };

      public constructor() {
        capture.constructors += 1;
      }

      public language(): this {
        return this;
      }

      public voice(): this {
        return this;
      }

      public assets(): this {
        return this;
      }

      public async load(): Promise<this> {
        return this;
      }

      public synthesize(text: string): { audio: Float32Array; sampleRate: number } {
        capture.mainTexts.push(text);
        return { audio: Float32Array.of(0.25), sampleRate: 24_000 };
      }

      public close(): void {
        capture.closed += 1;
      }
    },
  };
  const synth = await loadMoonshineSynthesizer({
    catalog: [entry],
    assets: memoryAssets(),
    runtime,
    language: "fr",
  });
  const iterator = synth.stream("Un. Deux.", { cleanup: false })[Symbol.asyncIterator]();
  const first = await iterator.next();
  expect(first.value?.text).toBe("Un.");
  expect(first.value?.sampleRate).toBe(22_050);
  const pending = iterator.next();
  await new Promise((resolveTick) => setTimeout(resolveTick, 0));
  expect(capture.workerTexts).toEqual(["Un.", "Deux."]);
  await synth.close();
  await expect(pending).rejects.toMatchObject({ code: "closed" });
  release?.();
  expect(capture.mainTexts).toEqual([]);
  expect(capture.closed).toBe(1);
});

test("Moonshine stream overrides cannot switch the loaded language or voice", async () => {
  const entry = await fixtureEntry();
  const synth = await loadMoonshineSynthesizer({
    catalog: [entry],
    assets: memoryAssets(),
    runtime: fakeMoonshineRuntime({ instances: [] }),
    language: "fr",
  });
  await expect(
    (async () => {
      for await (const _chunk of synth.stream("Hola.", { language: "es" })) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "unsupported_language" });
  await expect(
    (async () => {
      for await (const _chunk of synth.stream("Bonjour.", { voice: "kokoro_ef_dora" })) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "unsupported_voice" });
  await expect(
    (async () => {
      for await (const _chunk of synth.stream("Bonjour.", { voice: "missing" })) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "unsupported_voice" });
  for await (const _chunk of synth.stream("Bonjour.", {
    language: "fr-FR",
    voice: "kokoro_ff_siwis",
  })) {
    // Same normalized language and loaded voice is allowed.
  }
  await synth.close();
});

test("Moonshine loader verifies hashes and validates prefetch selection", async () => {
  const entry = await fixtureEntry();
  const bad = await fixtureEntry().then((base) => ({
    ...base,
    files: base.files.map((file) =>
      file.name === "fr/dict.tsv" ? { ...file, sha256: "0".repeat(64) } : file,
    ),
  }));
  const mismatch = await loadMoonshineSynthesizer({
    catalog: [bad],
    assets: memoryAssets(),
    runtime: fakeMoonshineRuntime({ instances: [] }),
    language: "fr",
  }).catch((error: unknown) => error);
  expect(mismatch).toBeInstanceOf(ModelAssetError);
  expect((mismatch as ModelAssetError).code).toBe("checksum_mismatch");

  const unverified = await loadMoonshineSynthesizer({
    catalog: [bad],
    assets: memoryAssets(),
    runtime: fakeMoonshineRuntime({ instances: [] }),
    language: "fr",
    validateChecksums: false,
  });
  await unverified.close();

  await expect(
    prefetchMoonshine({ catalog: [entry], assets: memoryAssets(), language: "en" }),
  ).rejects.toMatchObject({ code: "unsupported_language" });
  await expect(
    prefetchMoonshine({ catalog: [entry], assets: memoryAssets(), voice: "missing" }),
  ).rejects.toMatchObject({ code: "unsupported_voice" });
  await expect(
    prefetchMoonshine({
      catalog: [entry],
      assets: memoryAssets(),
      language: "fr",
      voice: "kokoro_ef_dora",
    }),
  ).rejects.toMatchObject({ code: "unsupported_voice" });
});

test("Moonshine prefetch caches verified files for offline use without starting the runtime", async () => {
  const entry = await fixtureEntry();
  const caches = installFakeCaches();
  const originalNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  try {
    const requestCounts = new Map<string, number>();
    const fetchImpl = (async (input: RequestInfo | URL) => {
      const url = String(input);
      requestCounts.set(url, (requestCounts.get(url) ?? 0) + 1);
      const name = decodeURIComponent(url.replace("https://mirror.example/", ""));
      const bytes = fixtureBytes[name];
      if (bytes === undefined) return new Response("missing", { status: 404 });
      return new Response(bytes, {
        status: 200,
        headers: { "content-length": String(bytes.length) },
      });
    }) as unknown as typeof fetch;
    const resolver = createDirectAssetResolver(MOONSHINE_MODEL_ID, {
      catalog: [entry],
      cacheName: "moonshine-offline-test",
      baseUrl: "https://mirror.example",
      fetch: fetchImpl,
    });
    const progress: Array<{ filesLoaded: number; filesTotal: number; fraction?: number }> = [];
    const runtimeCapture: FakeRuntimeCapture = { instances: [] };
    await prefetchMoonshine({
      catalog: [entry],
      assets: resolver,
      runtime: fakeMoonshineRuntime(runtimeCapture),
      language: "fr",
      onDownloadProgress: (item) => progress.push(item),
    });
    expect(requestCounts.size).toBe(frenchNeeded.length);
    expect([...requestCounts.keys()].sort()).toEqual(
      frenchNeeded.map((name) => `https://mirror.example/${encodeURIComponent(name)}`).sort(),
    );
    expect([...requestCounts.values()].every((count) => count === 1)).toBe(true);
    expect(progress.at(-1)).toMatchObject({
      filesLoaded: frenchNeeded.length,
      filesTotal: frenchNeeded.length,
      fraction: 1,
    });
    expect(runtimeCapture.instances).toHaveLength(0);

    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: { onLine: false },
    });
    let offlineFetches = 0;
    const offlineResolver = createDirectAssetResolver(MOONSHINE_MODEL_ID, {
      catalog: [entry],
      cacheName: "moonshine-offline-test",
      baseUrl: "https://mirror.example",
      fetch: (async () => {
        offlineFetches += 1;
        throw new TypeError("network unavailable");
      }) as unknown as typeof fetch,
    });
    await prefetchMoonshine({ catalog: [entry], assets: offlineResolver, language: "fr" });
    const offlineCapture: FakeRuntimeCapture = { instances: [] };
    const synth = await loadMoonshineSynthesizer({
      catalog: [entry],
      assets: offlineResolver,
      runtime: fakeMoonshineRuntime(offlineCapture),
      language: "fr",
    });
    const chunks: SpeechChunk[] = [];
    for await (const chunk of synth.stream("Hors ligne.")) chunks.push(chunk);
    expect(offlineFetches).toBe(0);
    expect(offlineCapture.instances[0]!.synthesized).toEqual(["Hors ligne."]);
    expect(chunks[0]?.text).toBe("Hors ligne.");
    await synth.close();
  } finally {
    if (originalNavigator === undefined) Reflect.deleteProperty(globalThis, "navigator");
    else Object.defineProperty(globalThis, "navigator", originalNavigator);
    caches.restore();
  }
});

test("Moonshine runtime loads lazily through the registry and closes every loaded instance", async () => {
  const entry = await fixtureEntry();
  const capture: FakeRuntimeCapture = { instances: [] };
  const registry = new SpeechRegistry();
  const loadOptions = {
    catalog: [entry],
    runtime: fakeMoonshineRuntime(capture),
  };
  expect(capture.instances).toHaveLength(0);
  registry.select({ language: "fr" });
  expect(capture.instances).toHaveLength(0);
  await registry.prefetchVoices({
    language: "fr",
    assets: memoryAssets(),
    loadOptions,
  });
  expect(capture.instances).toHaveLength(0);

  const french = await registry.load({
    language: "fr",
    assets: memoryAssets(),
    loadOptions,
  });
  const frenchAgain = await registry.load({
    language: "fr",
    assets: memoryAssets(),
    loadOptions,
  });
  expect(frenchAgain).toBe(french);
  expect(capture.instances).toHaveLength(1);
  await registry.load({ language: "es", assets: memoryAssets(), loadOptions });
  expect(capture.instances).toHaveLength(2);
  expect(capture.instances.every((instance) => instance.loaded === 1 && instance.closed === 0)).toBe(
    true,
  );
  const streaming = french as SpeechSynthesizer & { defaultVoice?: string };
  expect(streaming.defaultVoice).toBe("kokoro_ff_siwis");
  await registry.close();
  expect(capture.instances.map((instance) => instance.closed)).toEqual([1, 1]);
});

const integrationDir = process.env.SAP_MOONSHINE_TTS_ASSETS;
test.skipIf(integrationDir === undefined || integrationDir.length === 0)(
  "real Moonshine runtime synthesizes through the public API using pinned assets",
  async () => {
    const root = integrationDir!;
    const assets: LocalModelAssetResolver = {
      async url(path) {
        return `file://${resolve(root, "tts", path)}`;
      },
      async bytes(path) {
        const bytes = readFileSync(resolve(root, "tts", path));
        return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
      },
    };
    for (const [language, voice, text] of [
      ["es", "kokoro_ef_dora", "Hola."],
      ["fr", "kokoro_ff_siwis", "Bonjour."],
      ["it", "kokoro_if_sara", "Ciao."],
      ["pt", "kokoro_pf_dora", "Olá."],
    ] as const) {
      const registry = new SpeechRegistry();
      const synth = await registry.load({ language, voice, assets });
      const chunks: SpeechChunk[] = [];
      for await (const chunk of synth.stream(text)) chunks.push(chunk);
      expect(chunks.length).toBeGreaterThan(0);
      expect(chunks[0]?.text).toBe(text);
      expect(chunks[0]!.sampleRate).toBe(24_000);
      expect(chunks[0]!.audio.length).toBeGreaterThan(0);
      await registry.close();
    }
  },
  120_000,
);
