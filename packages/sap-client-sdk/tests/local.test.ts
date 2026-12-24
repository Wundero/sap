import { expect, test } from "bun:test";
import {
  LocalModelRegistry,
  LocalTranscriptionSession,
  builtInModels,
  detectWebGpuCapability,
  fromPcmStream,
  fromSegmentFunction,
  type LocalTranscriptUpdate,
  type LocalTranscriberInstance,
} from "../src/local";

test("registry selects default models and stays on Whistle for unknown language", () => {
  const registry = new LocalModelRegistry();
  expect(registry.select({ language: "fr", profile: "fast" }).model.id).toBe("cactus-whistle");
  expect(registry.select({ language: "en", profile: "fast" }).model.id).toBe("moonshine-tiny");
  expect(registry.select({ language: "es", profile: "fast" }).model.id).toBe("moonshine-tiny");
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
