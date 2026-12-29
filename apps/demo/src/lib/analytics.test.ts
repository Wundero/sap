import { describe, expect, test } from "bun:test";
import { calculateCost, mergeMetrics, splitLiveAudio, type CostRates } from "./analytics";

const free: CostRates = {
  currency: "USD",
  finalAudioMinute: null,
  liveAudioMinute: null,
  localDraftMinute: null,
};

describe("splitLiveAudio", () => {
  const started = 1_000;
  const stopped = 11_000;

  test("attributes server-drafted capture to server live processing", () => {
    expect(splitLiveAudio("server", started, stopped)).toEqual({
      localDraftAudioMs: 0,
      serverLiveAudioMs: 10_000,
    });
  });

  test("attributes local capture with no fallback to local drafting", () => {
    expect(splitLiveAudio("local", started, stopped)).toEqual({
      localDraftAudioMs: 10_000,
      serverLiveAudioMs: 0,
    });
  });

  test("splits at fallback without overlap", () => {
    expect(splitLiveAudio("local", started, stopped, 4_000)).toEqual({
      localDraftAudioMs: 3_000,
      serverLiveAudioMs: 7_000,
    });
  });

  test("clamps a fallback timestamp outside the capture interval", () => {
    expect(splitLiveAudio("local", started, stopped, started - 1)).toEqual({
      localDraftAudioMs: 0,
      serverLiveAudioMs: 10_000,
    });
    expect(splitLiveAudio("local", started, stopped, stopped + 1)).toEqual({
      localDraftAudioMs: 10_000,
      serverLiveAudioMs: 0,
    });
  });
});

describe("calculateCost", () => {
  test("prices each observed processor duration per minute", () => {
    const result = calculateCost(
      {
        handling: {
          finalAudioMs: 120_000,
          serverLiveAudioMs: 30_000,
          localDraftAudioMs: 60_000,
        },
      },
      { currency: "USD", finalAudioMinute: 0.02, liveAudioMinute: 0.01, localDraftMinute: 0 },
    );
    expect(result.items.map((item) => item.cost)).toEqual([0.04, 0.005, 0]);
    expect(result.total).toBeCloseTo(0.045);
  });

  test("treats an unset rate on a positive quantity as an incomplete total", () => {
    const result = calculateCost(
      { handling: { finalAudioMs: 60_000, serverLiveAudioMs: 0, localDraftAudioMs: 0 } },
      free,
    );
    expect(result.items[0]?.cost).toBeNull();
    expect(result.total).toBeNull();
  });

  test("does not require a rate for a zero quantity", () => {
    const result = calculateCost(
      { handling: { finalAudioMs: 0, serverLiveAudioMs: 0, localDraftAudioMs: 0 } },
      free,
    );
    expect(result.items.every((item) => item.cost === 0)).toBe(true);
    expect(result.total).toBe(0);
  });

  test("explicit zero is priced and distinct from null", () => {
    const result = calculateCost(
      { handling: { finalAudioMs: 60_000, localDraftAudioMs: 30_000 } },
      { ...free, finalAudioMinute: 0 },
    );
    expect(result.items[0]?.cost).toBe(0);
    expect(result.items[2]?.cost).toBeNull();
    expect(result.total).toBeNull();
  });
});

describe("mergeMetrics", () => {
  test("merges groups without dropping earlier observations", () => {
    const merged = mergeMetrics(
      {
        audio: { bytes: 1200, durationMs: 3000 },
        localDraft: { modelId: "moonshine-tiny", loadMs: 50 },
      },
      {
        audio: { channels: 1 },
        handling: { localDraftAudioMs: 3000 },
        localDraft: { draftCount: 4 },
      },
    );
    expect(merged).toEqual({
      audio: { bytes: 1200, durationMs: 3000, channels: 1 },
      handling: { localDraftAudioMs: 3000 },
      localDraft: { modelId: "moonshine-tiny", loadMs: 50, draftCount: 4 },
    });
  });
});
