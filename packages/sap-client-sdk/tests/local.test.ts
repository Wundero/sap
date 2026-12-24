import { expect, test } from "bun:test";
import {
  LocalModelRegistry,
  LocalTranscriptionSession,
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
