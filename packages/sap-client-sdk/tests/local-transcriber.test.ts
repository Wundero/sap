import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { TinyAsrDirectBackend, TinyAsrWorkerBackend } from "../src/tinyasr-backend";
import {
  LocalModelRegistry,
  PINNED_MODEL_FILES,
  createLocalTranscriber,
  loadTinyAsrModel,
  planTinyAsrFiles,
  prefetchModels,
  resolveTinyAsrPack,
  type LocalModelAssetResolver,
  type LocalPcmFrame,
  type LocalTranscriptUpdate,
  type TinyAsrBackend,
  type TinyAsrEvent,
  type TinyAsrWord,
} from "../src/local-entry";
import type { ModelCatalogEntry } from "../src/model-catalog";

function namedAssets(requested?: string[], checkAbort = false): LocalModelAssetResolver {
  return {
    async url(path) {
      return `memory://models/${path}`;
    },
    async bytes(path, options) {
      requested?.push(path);
      if (checkAbort && options?.signal?.aborted === true) {
        throw new DOMException("aborted", "AbortError");
      }
      const bytes = new TextEncoder().encode(`bytes:${path}`);
      options?.onProgress?.(bytes.length, bytes.length);
      return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
    },
  };
}

interface FakeBackendCalls {
  loadModels: string[];
  loadLid: number;
  detect: Array<{ lid: number; samples: number; candidates?: string }>;
  freeLid: number;
  createSession: Array<{ model: number; language: string; options?: unknown }>;
  sessionPush: number;
  sessionFinish: number;
  freeSession: number;
  createFile: Array<{ model: number; language: string; options?: unknown }>;
  filePush: number;
  fileFinish: number;
  freeFile: number;
  freeModel: number;
  close: number;
}

interface FakeBackendBehavior {
  detect?: (samples: number, candidates?: string) => { language: string; probability: number } | null;
  sessionPush?: (call: number) => TinyAsrEvent[];
  sessionFinish?: () => TinyAsrEvent[];
  filePush?: (call: number) => TinyAsrWord[][];
  fileFinish?: () => TinyAsrWord[][];
}

function fakeBackend(behavior: FakeBackendBehavior = {}): {
  backend: TinyAsrBackend;
  calls: FakeBackendCalls;
} {
  const calls: FakeBackendCalls = {
    loadModels: [],
    loadLid: 0,
    detect: [],
    freeLid: 0,
    createSession: [],
    sessionPush: 0,
    sessionFinish: 0,
    freeSession: 0,
    createFile: [],
    filePush: 0,
    fileFinish: 0,
    freeFile: 0,
    freeModel: 0,
    close: 0,
  };
  let nextHandle = 10;
  let sessionPushCount = 0;
  let filePushCount = 0;
  const backend: TinyAsrBackend = {
    async loadModels(asr, vad) {
      calls.loadModels.push(
        `${new TextDecoder().decode(asr)}|${new TextDecoder().decode(vad)}`,
      );
      return { model: nextHandle++, languages: ["en", "fr", "no-Bokmål"] };
    },
    async freeModel() {
      calls.freeModel += 1;
    },
    async loadLid() {
      calls.loadLid += 1;
      return nextHandle++;
    },
    async detectLanguage(lid, samples, candidates) {
      calls.detect.push({
        lid,
        samples: samples.length,
        ...(candidates === undefined ? {} : { candidates }),
      });
      return behavior.detect
        ? behavior.detect(samples.length, candidates)
        : { language: "en", probability: 0.95 };
    },
    async freeLid() {
      calls.freeLid += 1;
    },
    async createSession(model, language, options) {
      calls.createSession.push({
        model,
        language,
        ...(options === undefined ? {} : { options }),
      });
      return nextHandle++;
    },
    async sessionPush() {
      calls.sessionPush += 1;
      sessionPushCount += 1;
      return behavior.sessionPush ? behavior.sessionPush(sessionPushCount) : [];
    },
    async sessionFinish() {
      calls.sessionFinish += 1;
      return behavior.sessionFinish ? behavior.sessionFinish() : [];
    },
    async freeSession() {
      calls.freeSession += 1;
    },
    async createFile(model, language, options) {
      calls.createFile.push({
        model,
        language,
        ...(options === undefined ? {} : { options }),
      });
      return nextHandle++;
    },
    async filePush() {
      calls.filePush += 1;
      filePushCount += 1;
      return behavior.filePush ? behavior.filePush(filePushCount) : [];
    },
    async fileFinish() {
      calls.fileFinish += 1;
      return behavior.fileFinish ? behavior.fileFinish() : [];
    },
    async freeFile() {
      calls.freeFile += 1;
    },
    async close() {
      calls.close += 1;
    },
  };
  return { backend, calls };
}

function audio(ms = 200): Float32Array {
  return new Float32Array(Math.round((ms / 1000) * 16_000)).fill(0.1);
}

function frameSamples(ms = 200): LocalPcmFrame {
  return {
    samples: audio(ms),
    sampleRate: 16_000,
    startMs: 0,
    endMs: ms,
    streamId: 0,
    channelIndex: 0,
  };
}

test("tinyasr pack resolution prefers en-ru-uk for English and handles aliases", () => {
  expect(resolveTinyAsrPack("en")).toMatchObject({
    packId: "en-ru-uk",
    file: "en-ru-uk.tzf",
    modelLanguage: "en",
  });
  expect(resolveTinyAsrPack("en-US").packId).toBe("en-ru-uk");
  expect(resolveTinyAsrPack("fr")).toMatchObject({ packId: "fr-de", modelLanguage: "fr" });
  expect(resolveTinyAsrPack("nb")).toMatchObject({
    packId: "nl-sv-no-da-is-af",
    modelLanguage: "no-Bokmål",
  });
  expect(resolveTinyAsrPack("sr-Cyrl")).toMatchObject({
    packId: "bg-sr-hr-bs-sl-mk",
    modelLanguage: "sr",
  });
  expect(resolveTinyAsrPack("zh")).toMatchObject({ packId: "zh", modelLanguage: "zh-Hans" });
  expect(() => resolveTinyAsrPack("xx")).toThrow("does not support language 'xx'");
});

test("tinyasr prefetch and load plan select the same explicit files", () => {
  const plan = planTinyAsrFiles({ language: "en" });
  expect(plan.files.map((file) => file.name)).toEqual(["silero_vad.onnx", "en-ru-uk.tzf"]);
  expect(plan.auto).toBe(false);
  expect(plan.language).toBe("en");

  const auto = planTinyAsrFiles({ language: "auto", expectedLanguages: ["en", "fr"] }, true);
  expect(auto.auto).toBe(true);
  expect(auto.files.map((file) => file.name)).toEqual([
    "silero_vad.onnx",
    "tinylid.bin",
    "en-ru-uk.tzf",
    "fr-de.tzf",
  ]);
  expect(auto.candidates).toEqual(["en", "fr"]);

  const singleExpected = planTinyAsrFiles({ language: "auto", expectedLanguages: ["en"] });
  expect(singleExpected.auto).toBe(false);
  expect(singleExpected.files.map((file) => file.name)).toEqual([
    "silero_vad.onnx",
    "en-ru-uk.tzf",
  ]);
});

test("prefetchModels supports language/model selections, progress, multiple entries, and cancellation", async () => {
  const requested: string[] = [];
  const progress: Array<{ modelId: string; file: string; fraction?: number }> = [];
  const results = await prefetchModels(
    [
      {
        language: "en",
        onProgress: (entry) => progress.push(entry),
      },
      {
        model: "cactus-whistle",
        language: "en",
      },
    ],
    {
      assets: namedAssets(requested),
      validateChecksums: false,
    },
  );
  expect(results.map((result) => result.modelId)).toEqual(["tinyasr", "cactus-whistle"]);
  expect(results[0]!.files).toEqual(["silero_vad.onnx", "en-ru-uk.tzf"]);
  expect(results[1]!.files).toEqual(["whistle.cact"]);
  expect(requested).toEqual(["silero_vad.onnx", "en-ru-uk.tzf", "whistle.cact"]);
  expect(progress.length).toBeGreaterThan(0);
  expect(progress.every((entry) => entry.modelId === "tinyasr")).toBe(true);
  expect(progress.at(-1)).toMatchObject({ filesLoaded: 2, filesTotal: 2 });

  const controller = new AbortController();
  const cancelledRequested: string[] = [];
  const pending = prefetchModels(
    { language: "fr", signal: controller.signal },
    {
      assets: namedAssets(cancelledRequested, true),
      validateChecksums: false,
      onProgress: (entry) => {
        if (entry.filesLoaded === 0 && entry.loaded === 0) controller.abort();
      },
    },
  );
  const cancelled = await pending.then(
    () => undefined,
    (error) => error,
  );
  expect((cancelled as { name?: string }).name).toBe("AbortError");
  expect(cancelledRequested).toEqual(["silero_vad.onnx"]);

  await expect(
    prefetchModels(
      { model: "moonshine-tiny", language: "fr" },
      { assets: namedAssets(), validateChecksums: false },
    ),
  ).rejects.toThrow("does not support language");
  await expect(
    prefetchModels(
      { language: "xx" },
      { assets: namedAssets(), validateChecksums: false },
    ),
  ).rejects.toThrow("does not support language");
});

test("createLocalTranscriber full pass downloads tinyasr files, passes terms, returns words, and closes", async () => {
  const requested: string[] = [];
  const { backend, calls } = fakeBackend({
    fileFinish: () => [
      [
        { text: "full", start: 0, end: 0.4 },
        { text: "pass", start: 0.4, end: 0.8 },
      ],
    ],
  });
  const transcriber = await createLocalTranscriber({
    language: "en",
    terms: ["Samantha"],
    assets: namedAssets(requested),
    validateChecksums: false,
    tinyAsrBackend: backend,
  });
  expect(requested).toEqual(["silero_vad.onnx", "en-ru-uk.tzf"]);
  expect(transcriber.modelId).toBe("tinyasr");
  expect(calls.loadLid).toBe(0);
  expect(calls.loadModels).toEqual(["bytes:en-ru-uk.tzf|bytes:silero_vad.onnx"]);
  const updates: LocalTranscriptUpdate[] = [];
  const result = await transcriber.transcribe(audio(200), {
    onUpdate: (update) => updates.push(update),
  });
  expect(result.text).toBe("full pass");
  expect(result.words.map((word) => [word.text, word.startMs, word.endMs])).toEqual([
    ["full", 0, 400],
    ["pass", 400, 800],
  ]);
  expect(result.language).toBe("en");
  expect(updates).toHaveLength(1);
  expect(calls.createFile).toHaveLength(1);
  expect(calls.createFile[0]!.options).toMatchObject({ terms: ["Samantha"], beam: 1 });
  expect(calls.fileFinish).toBe(1);
  expect(calls.freeFile).toBe(1);
  expect(transcriber.getAudio()).toBeUndefined();
  await transcriber.close();
  expect(calls.freeModel).toBe(1);
  expect(calls.close).toBe(1);
  await expect(transcriber.transcribe(audio(20))).rejects.toThrow("closed");
});

test("createLocalTranscriber applies per-call terms such as a wake phrase", async () => {
  const requested: string[] = [];
  const { backend, calls } = fakeBackend({
    fileFinish: () => [[{ text: "hey sap", start: 0, end: 0.4 }]],
  });
  const transcriber = await createLocalTranscriber({
    language: "en",
    assets: namedAssets(requested),
    validateChecksums: false,
    tinyAsrBackend: backend,
  });
  const result = await transcriber.transcribe(audio(200), { terms: ["hey sap"] });
  expect(result.text).toBe("hey sap");
  expect(calls.createFile).toHaveLength(1);
  expect(calls.createFile[0]!.options).toMatchObject({ terms: ["hey sap"] });
  await transcriber.close();
});

test("createLocalTranscriber live and live-then-full modes expose immediate text, words, and end-of-turn events", async () => {
  const liveBackend = fakeBackend({
    sessionPush: (call) =>
      call === 1
        ? [
            {
              type: "partial",
              open: [{ text: "hel", start: 0, end: 0.2 }],
              tail: [],
            },
          ]
        : [
            {
              type: "commit",
              words: [
                { text: "hello", start: 0, end: 0.2 },
                { text: "world", start: 0.3, end: 0.5 },
              ],
            },
          ],
    sessionFinish: () => [{ type: "eou", at: 0.5, p: 0.93 }],
  });
  const live = await createLocalTranscriber({
    language: "en",
    mode: "live",
    assets: namedAssets(),
    validateChecksums: false,
    tinyAsrBackend: liveBackend.backend,
  });
  const liveUpdates: LocalTranscriptUpdate[] = [];
  const liveResult = await live.transcribe(audio(200), {
    onUpdate: (update) => liveUpdates.push(update),
  });
  expect(liveResult.text).toBe("hello world");
  expect(liveResult.words.map((word) => [word.text, word.startMs, word.endMs])).toEqual([
    ["hello", 0, 200],
    ["world", 300, 500],
  ]);
  expect(liveResult.endOfTurn).toBe(true);
  expect(liveResult.endOfTurnProbability).toBe(0.93);
  expect(liveUpdates.map((update) => update.kind)).toEqual(["partial", "commit", "end_of_turn"]);
  expect(liveUpdates[2]).toMatchObject({
    endOfTurn: true,
    endOfTurnProbability: 0.93,
    text: "",
  });
  expect(liveBackend.calls.sessionFinish).toBe(1);
  expect(liveBackend.calls.freeSession).toBe(1);
  await live.close();

  const bothBackend = fakeBackend({
    sessionPush: () => [
      {
        type: "commit",
        words: [{ text: "live", start: 0, end: 0.2 }],
      },
    ],
    sessionFinish: () => [],
    fileFinish: () => [
      [{ text: "full", start: 0, end: 0.2 }],
      [{ text: "pass", start: 0.2, end: 0.4 }],
    ],
  });
  const both = await createLocalTranscriber({
    language: "en",
    mode: "live-then-full",
    assets: namedAssets(),
    validateChecksums: false,
    tinyAsrBackend: bothBackend.backend,
  });
  const updates: LocalTranscriptUpdate[] = [];
  const bothResult = await both.transcribe(audio(200), {
    onUpdate: (update) => updates.push(update),
  });
  expect(bothResult.text).toBe("full pass");
  expect(updates.some((update) => update.kind === "commit" && update.text === "live")).toBe(true);
  expect(updates.filter((update) => update.replace === true)).toHaveLength(1);
  expect(updates.find((update) => update.replace === true)?.text).toBe("full");
  await both.close();
});

test("live-then-full clears stale live text when the full pass has no words", async () => {
  const { backend } = fakeBackend({
    sessionPush: () => [
      {
        type: "commit",
        words: [{ text: "live only", start: 0, end: 0.2 }],
      },
    ],
    sessionFinish: () => [],
    fileFinish: () => [],
  });
  const transcriber = await createLocalTranscriber({
    language: "en",
    mode: "live-then-full",
    assets: namedAssets(),
    validateChecksums: false,
    tinyAsrBackend: backend,
  });
  const updates: LocalTranscriptUpdate[] = [];
  const result = await transcriber.transcribe(audio(200), {
    onUpdate: (update) => updates.push(update),
  });
  expect(result.text).toBe("");
  expect(result.words).toEqual([]);
  expect(updates.some((update) => update.text === "live only")).toBe(true);
  expect(updates.at(-1)).toMatchObject({ replace: true, text: "", words: [] });
  await transcriber.close();
});

test("language auto uses tinylid and downloads only the chosen pack; English-only never downloads tinylid", async () => {
  const requested: string[] = [];
  const { backend, calls } = fakeBackend({
    detect: (_samples, candidates) => {
      expect(candidates).toBe("en,fr");
      return { language: "en", probability: 0.91 };
    },
    fileFinish: () => [[{ text: "auto", start: 0, end: 0.2 }]],
  });
  const transcriber = await createLocalTranscriber({
    language: "auto",
    expectedLanguages: ["en", "fr"],
    assets: namedAssets(requested),
    validateChecksums: false,
    tinyAsrBackend: backend,
  });
  expect(requested).toEqual(["silero_vad.onnx", "tinylid.bin"]);
  const result = await transcriber.transcribe(audio(1_100));
  expect(result.text).toBe("auto");
  expect(result.language).toBe("en");
  expect(requested).toContain("en-ru-uk.tzf");
  expect(requested).not.toContain("fr-de.tzf");
  expect(calls.loadLid).toBe(1);
  expect(calls.detect[0]).toMatchObject({ candidates: "en,fr" });
  expect(calls.loadModels).toHaveLength(1);
  await transcriber.close();
  expect(calls.freeLid).toBe(1);

  const explicitRequested: string[] = [];
  const explicit = await createLocalTranscriber({
    language: "en",
    assets: namedAssets(explicitRequested),
    validateChecksums: false,
    tinyAsrBackend: fakeBackend({
      fileFinish: () => [[{ text: "english", start: 0, end: 0.2 }]],
    }).backend,
  });
  await explicit.transcribe(audio(200));
  expect(explicitRequested).toEqual(["silero_vad.onnx", "en-ru-uk.tzf"]);
  expect(explicitRequested).not.toContain("tinylid.bin");
  await explicit.close();

  const singleRequested: string[] = [];
  const singleBackend = fakeBackend({
    fileFinish: () => [[{ text: "single", start: 0, end: 0.2 }]],
  });
  const single = await createLocalTranscriber({
    language: "auto",
    expectedLanguages: ["en"],
    assets: namedAssets(singleRequested),
    validateChecksums: false,
    tinyAsrBackend: singleBackend.backend,
  });
  await single.transcribe(audio(200));
  expect(singleRequested).toEqual(["silero_vad.onnx", "en-ru-uk.tzf"]);
  expect(singleBackend.calls.loadLid).toBe(0);
  expect(singleBackend.calls.detect).toHaveLength(0);
  await single.close();
});

test("createLocalTranscriber transcribeStream yields updates as frames arrive", async () => {
  const { backend, calls } = fakeBackend({
    sessionPush: (call) =>
      call === 1
        ? [
            {
              type: "commit",
              words: [{ text: "streamed", start: 0, end: 0.2 }],
            },
          ]
        : [],
    sessionFinish: () => [{ type: "eou", at: 0.2, p: 0.8 }],
  });
  const transcriber = await createLocalTranscriber({
    language: "en",
    mode: "live",
    assets: namedAssets(),
    validateChecksums: false,
    tinyAsrBackend: backend,
  });
  const updates: LocalTranscriptUpdate[] = [];
  for await (const update of transcriber.transcribeStream(
    (async function* () {
      yield { ...frameSamples(100), startMs: 500, endMs: 600 };
      yield { ...frameSamples(100), startMs: 600, endMs: 700 };
    })(),
  )) {
    updates.push(update);
  }
  expect(updates.map((update) => update.text)).toEqual(["streamed", ""]);
  expect(updates[0]?.words?.[0]).toMatchObject({ text: "streamed", startMs: 500, endMs: 700 });
  expect(updates[1]).toMatchObject({
    endOfTurn: true,
    endOfTurnProbability: 0.8,
    startMs: 700,
    endMs: 700,
  });
  expect(calls.sessionPush).toBe(2);
  await transcriber.close();
});

test("retainAudio keeps audio only when requested and close drops memory", async () => {
  const { backend, calls } = fakeBackend({
    fileFinish: () => [[{ text: "kept", start: 0, end: 0.2 }]],
  });
  const instance = await loadTinyAsrModel(namedAssets(), {
    language: "en",
    retainAudio: true,
    validateChecksums: false,
    tinyAsrBackend: backend,
  });
  const updates: LocalTranscriptUpdate[] = [];
  for await (const update of instance.transcribe({
    frames: (async function* () {
      yield frameSamples(200);
    })(),
    language: "en",
  })) {
    updates.push(update);
  }
  expect(updates[0]?.text).toBe("kept");
  expect(instance.getAudio()?.length).toBe(3_200);
  await instance.close();
  expect(instance.getAudio()).toBeUndefined();
  expect(calls.freeModel).toBe(1);
  expect(calls.close).toBe(1);

  const withoutRetain = await createLocalTranscriber({
    language: "en",
    assets: namedAssets(),
    validateChecksums: false,
    tinyAsrBackend: fakeBackend({
      fileFinish: () => [[{ text: "discarded", start: 0, end: 0.2 }]],
    }).backend,
  });
  await withoutRetain.transcribe(audio(200));
  expect(withoutRetain.getAudio()).toBeUndefined();
  await withoutRetain.close();

  const withRetain = await createLocalTranscriber({
    language: "en",
    retainAudio: true,
    assets: namedAssets(),
    validateChecksums: false,
    tinyAsrBackend: fakeBackend({
      fileFinish: () => [[{ text: "kept", start: 0, end: 0.2 }]],
    }).backend,
  });
  await withRetain.transcribe(audio(200));
  expect(withRetain.getAudio()?.length).toBe(3_200);
  await withRetain.close();
  expect(withRetain.getAudio()).toBeUndefined();
});

test("Whistle, Moonshine, and Parakeet work through createLocalTranscriber", async () => {
  const whistleRuntime = {
    async createWhistle() {
      return {
        async transcribe() {
          return { text: "whistle", language: "fr" };
        },
        async close() {},
      };
    },
  };
  const whistle = await createLocalTranscriber({
    model: "cactus-whistle",
    language: "fr",
    assets: namedAssets(),
    validateChecksums: false,
    loadOptions: { runtime: whistleRuntime, windowMs: 2_000, minUpdateMs: 100 },
  });
  expect((await whistle.transcribe(audio(200))).text).toBe("whistle");
  await whistle.close();

  const moonshineRuntime = {
    ModelArch: { TinyStreaming: 2, SmallStreaming: 4 },
    TranscribeFlags: { ForceUpdate: 1 },
    Transcriber: {
      async load() {
        return {
          createStream() {
            return {
              start() {},
              addAudio() {},
              transcribe() {
                return {
                  lines: [
                    { id: "1", text: "moonshine", startTime: 0, duration: 0.2, isComplete: true },
                  ],
                };
              },
              close() {},
            };
          },
          close() {},
        };
      },
    },
  };
  const moonshine = await createLocalTranscriber({
    model: "moonshine-tiny",
    language: "en",
    assets: namedAssets(),
    validateChecksums: false,
    loadOptions: { runtime: moonshineRuntime },
  });
  expect((await moonshine.transcribe(audio(200))).text).toBe("moonshine");
  await moonshine.close();

  const parakeetRuntime = {
    async fromUrls() {
      return {
        async transcribeLongAudio() {
          return { text: "parakeet" };
        },
        clearIncrementalCache() {},
        resetMelCache() {},
      };
    },
  };
  const parakeet = await createLocalTranscriber({
    model: "parakeet-v3",
    language: "en",
    assets: namedAssets(),
    validateChecksums: false,
    loadOptions: {
      runtime: parakeetRuntime,
      backend: "wasm",
      wasmPaths: "/ort/",
      windowMs: 2_000,
      minUpdateMs: 100,
    },
  });
  expect((await parakeet.transcribe(audio(200))).text).toBe("parakeet");
  await parakeet.close();
});

test("wrong chosen language fails rather than switching models", async () => {
  await expect(
    createLocalTranscriber({
      model: "moonshine-tiny",
      assets: namedAssets(),
      validateChecksums: false,
    }),
  ).rejects.toThrow("cannot detect language");
  await expect(
    prefetchModels(
      { model: "moonshine-tiny" },
      { assets: namedAssets(), validateChecksums: false },
    ),
  ).rejects.toThrow("cannot detect language");
  await expect(
    createLocalTranscriber({
      model: "moonshine-tiny",
      language: "fr",
      assets: namedAssets(),
      validateChecksums: false,
    }),
  ).rejects.toThrow("does not support language");
  await expect(
    createLocalTranscriber({
      model: "tinyasr",
      language: "xx",
      assets: namedAssets(),
      validateChecksums: false,
    }),
  ).rejects.toThrow("does not support language");
  const registry = new LocalModelRegistry();
  expect(() => registry.select({ modelId: "parakeet-v3", language: "ar" })).toThrow(
    "does not support language",
  );
});

function sha256(bytes: Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

function installFakeCaches(): { restore: () => void } {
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
  const originalCaches = Object.getOwnPropertyDescriptor(globalThis, "caches");
  Object.defineProperty(globalThis, "caches", { configurable: true, value: fakeCaches });
  return {
    restore() {
      if (originalCaches === undefined) Reflect.deleteProperty(globalThis, "caches");
      else Object.defineProperty(globalThis, "caches", originalCaches);
    },
  };
}

test("prefetched tinyasr files are reused offline and no server requests are made", async () => {
  const pack = new TextEncoder().encode("pack");
  const vad = new TextEncoder().encode("vad");
  const makeFile = (name: string, bytes: Uint8Array) => ({
    name,
    url: `https://models.example/tinyasr/${name}`,
    sha256: sha256(bytes),
    sizeBytes: bytes.length,
    mediaType: "application/octet-stream",
  });
  const catalog: ModelCatalogEntry[] = [
    {
      id: "tinyasr",
      name: "tinyasr",
      version: "test@v1",
      languages: ["en"],
      license: "Apache-2.0",
      attribution: "test",
      files: [makeFile("silero_vad.onnx", vad), makeFile("en-ru-uk.tzf", pack)],
    },
  ];
  const requests: string[] = [];
  const fetchImpl = (async (input: RequestInfo | URL) => {
    const url = String(input);
    requests.push(url);
    if (url.endsWith("/silero_vad.onnx")) {
      return new Response(vad, { status: 200, headers: { "content-length": String(vad.length) } });
    }
    if (url.endsWith("/en-ru-uk.tzf")) {
      return new Response(pack, { status: 200, headers: { "content-length": String(pack.length) } });
    }
    return new Response("missing", { status: 404 });
  }) as unknown as typeof fetch;
  const caches = installFakeCaches();
  const originalNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  try {
    const direct = { catalog, fetch: fetchImpl, cacheName: "local-offline-test" };
    const results = await prefetchModels(
      { language: "en" },
      { direct, cacheName: "local-offline-test", validateChecksums: false },
    );
    expect(results[0]!.files).toEqual(["silero_vad.onnx", "en-ru-uk.tzf"]);
    expect(requests).toEqual([
      "https://models.example/tinyasr/silero_vad.onnx",
      "https://models.example/tinyasr/en-ru-uk.tzf",
    ]);

    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: { onLine: false },
    });
    const { backend, calls } = fakeBackend({
      fileFinish: () => [[{ text: "offline", start: 0, end: 0.2 }]],
    });
    const transcriber = await createLocalTranscriber({
      language: "en",
      direct,
      cacheName: "local-offline-test",
      validateChecksums: false,
      tinyAsrBackend: backend,
    });
    const result = await transcriber.transcribe(audio(200));
    expect(result.text).toBe("offline");
    expect(requests).toHaveLength(2);
    expect(requests.every((url) => url.startsWith("https://models.example/"))).toBe(true);
    expect(calls.loadModels).toHaveLength(1);
    await transcriber.close();
  } finally {
    caches.restore();
    if (originalNavigator === undefined) Reflect.deleteProperty(globalThis, "navigator");
    else Object.defineProperty(globalThis, "navigator", originalNavigator);
  }
});

test("auto prefetch with expectedLanguages works offline for the detected language", async () => {
  const files: Record<string, Uint8Array> = {
    "silero_vad.onnx": new TextEncoder().encode("vad"),
    "tinylid.bin": new TextEncoder().encode("lid"),
    "en-ru-uk.tzf": new TextEncoder().encode("en pack"),
    "fr-de.tzf": new TextEncoder().encode("fr pack"),
  };
  const catalog: ModelCatalogEntry[] = [
    {
      id: "tinyasr",
      name: "tinyasr",
      version: "test@v1",
      languages: ["en", "fr"],
      license: "Apache-2.0",
      attribution: "test",
      files: Object.entries(files).map(([name, bytes]) => ({
        name,
        url: `https://models.example/auto/${name}`,
        sha256: sha256(bytes),
        sizeBytes: bytes.length,
        mediaType: "application/octet-stream",
      })),
    },
  ];
  let requests = 0;
  const fetchImpl = (async (input: RequestInfo | URL) => {
    requests += 1;
    const name = String(input).split("/").pop() ?? "";
    const bytes = files[name];
    if (bytes === undefined) return new Response("missing", { status: 404 });
    return new Response(bytes, { status: 200, headers: { "content-length": String(bytes.length) } });
  }) as unknown as typeof fetch;
  const caches = installFakeCaches();
  const originalNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  try {
    const direct = { catalog, fetch: fetchImpl, cacheName: "local-auto-offline" };
    const results = await prefetchModels(
      { language: "auto", expectedLanguages: ["en", "fr"] },
      { direct, cacheName: "local-auto-offline", validateChecksums: false },
    );
    expect(results[0]!.files).toEqual([
      "silero_vad.onnx",
      "tinylid.bin",
      "en-ru-uk.tzf",
      "fr-de.tzf",
    ]);
    expect(requests).toBe(4);

    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: { onLine: false },
    });
    const { backend, calls } = fakeBackend({
      detect: () => ({ language: "fr", probability: 0.9 }),
      fileFinish: () => [[{ text: "bonjour", start: 0, end: 0.2 }]],
    });
    const transcriber = await createLocalTranscriber({
      language: "auto",
      expectedLanguages: ["en", "fr"],
      direct,
      cacheName: "local-auto-offline",
      validateChecksums: false,
      tinyAsrBackend: backend,
    });
    const result = await transcriber.transcribe(audio(1_100));
    expect(result).toMatchObject({ text: "bonjour", language: "fr" });
    expect(requests).toBe(4);
    expect(calls.loadModels).toHaveLength(1);
    expect(calls.loadModels[0]).toContain("fr pack");
    await transcriber.close();
  } finally {
    caches.restore();
    if (originalNavigator === undefined) Reflect.deleteProperty(globalThis, "navigator");
    else Object.defineProperty(globalThis, "navigator", originalNavigator);
  }
});

test("worker init transfers copies so a failed Worker can fall back to the direct engine", async () => {
  const wasmBytes = readFileSync(new URL("../assets/tinyasr/tinyasr.wasm", import.meta.url));
  const wasm = wasmBytes.buffer.slice(
    wasmBytes.byteOffset,
    wasmBytes.byteOffset + wasmBytes.byteLength,
  );
  const fallbackWasm = wasm.slice(0);
  const transferred: Array<{ wasm: number; fallbackWasm: number }> = [];
  const worker = {
    onmessage: null as ((event: { data: unknown }) => void) | null,
    onerror: null as ((event: unknown) => void) | null,
    postMessage(message: unknown, transfer?: readonly Transferable[]) {
      const request = message as {
        id: number;
        type: string;
        wasm?: ArrayBuffer;
        fallbackWasm?: ArrayBuffer;
      };
      if (request.type === "init") {
        transferred.push({
          wasm: request.wasm?.byteLength ?? 0,
          fallbackWasm: request.fallbackWasm?.byteLength ?? 0,
        });
        // Model browser transfer semantics: transferring detaches the sent buffers.
        structuredClone(message, { transfer: [...(transfer ?? [])] });
        queueMicrotask(() =>
          worker.onmessage?.({
            data: { id: request.id, ok: false, error: "worker unavailable" },
          }),
        );
      }
    },
    terminate() {},
  };
  const backend = new TinyAsrWorkerBackend(worker);
  await expect(backend.init(wasm, 1, fallbackWasm)).rejects.toThrow("worker unavailable");

  // The worker received bytes and detached its own copies; local buffers stay usable.
  expect(transferred).toEqual([
    { wasm: wasmBytes.byteLength, fallbackWasm: wasmBytes.byteLength },
  ]);
  expect(wasm.byteLength).toBe(wasmBytes.byteLength);
  expect(fallbackWasm.byteLength).toBe(wasmBytes.byteLength);
  const direct = new TinyAsrDirectBackend();
  await direct.init(wasm);
  await direct.init(fallbackWasm);
  await direct.close();
});

test("pinned tinyasr files and pack metadata stay aligned", () => {
  expect(PINNED_MODEL_FILES.tinyasr?.map((file) => file.name)).toContain("en-ru-uk.tzf");
  expect(PINNED_MODEL_FILES.tinyasr?.map((file) => file.name)).toContain("tinylid.bin");
  const plan = planTinyAsrFiles({ language: "fr" });
  expect(plan.files.every((file) => PINNED_MODEL_FILES.tinyasr!.includes(file))).toBe(true);
});
