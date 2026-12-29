import { describe, expect, test } from "bun:test";
import {
  calculateCost,
  computeRunTimings,
  mergeMetrics,
  splitLiveAudio,
  type CostRates,
} from "./analytics";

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
      {
        currency: "USD",
        finalAudioMinute: 0.02,
        liveAudioMinute: 0.01,
        localDraftMinute: 0,
      },
    );
    expect(result.items.map((item) => item.cost)).toEqual([0.04, 0.005, 0]);
    expect(result.total).toBeCloseTo(0.045);
  });

  test("treats an unset rate on a positive quantity as an incomplete total", () => {
    const result = calculateCost(
      {
        handling: {
          finalAudioMs: 60_000,
          serverLiveAudioMs: 0,
          localDraftAudioMs: 0,
        },
      },
      free,
    );
    expect(result.items[0]?.cost).toBeNull();
    expect(result.total).toBeNull();
  });

  test("does not require a rate for a zero quantity", () => {
    const result = calculateCost(
      {
        handling: {
          finalAudioMs: 0,
          serverLiveAudioMs: 0,
          localDraftAudioMs: 0,
        },
      },
      free,
    );
    expect(result.items.every((item) => item.cost === 0)).toBe(true);
    expect(result.total).toBe(0);
  });

  test("treats a missing measurement as a gap rather than zero", () => {
    const result = calculateCost({}, { currency: "USD", finalAudioMinute: 0.02, liveAudioMinute: 0.01, localDraftMinute: 0 });
    expect(result.items.map((item) => item.cost)).toEqual([null, null, null]);
    expect(result.total).toBeNull();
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

describe("computeRunTimings", () => {
  const t = (seconds: number) =>
    new Date(Date.UTC(2026, 0, 1, 0, 0, seconds)).toISOString();

  test("measures preparation, first draft, and stop-to-ready for live runs", () => {
    const timings = computeRunTimings(
      { createdAt: t(0), submittedAt: t(7), completedAt: t(20) },
      [
        { type: "capture_started", at: t(3) },
        { type: "first_local_draft", at: t(4) },
        { type: "first_server_draft", at: t(5) },
        { type: "capture_stopped", at: t(7) },
      ],
    );
    expect(timings.map(({ key, ms }) => ({ key, ms }))).toEqual([
      { key: "prepare", ms: 3000 },
      { key: "first_draft", ms: 1000 },
      { key: "stop_to_ready", ms: 13000 },
      { key: "submit_to_ready", ms: 13000 },
      { key: "total", ms: 20000 },
    ]);
  });

  test("uses server draft latency when no local draft arrives first and ignores draft events before capture", () => {
    const timings = computeRunTimings(
      { createdAt: t(0), submittedAt: t(5), completedAt: null },
      [
        { type: "first_local_draft", at: t(1) },
        { type: "capture_started", at: t(2) },
        { type: "first_server_draft", at: t(4) },
      ],
    );
    expect(timings.map(({ key, ms }) => ({ key, ms }))).toEqual([
      { key: "prepare", ms: 2000 },
      { key: "first_draft", ms: 2000 },
    ]);
  });

  test("measures upload submission to completion when there is no capture stopped event", () => {
    const timings = computeRunTimings(
      { createdAt: t(0), submittedAt: t(5), completedAt: t(15) },
      [],
    );
    expect(timings.map(({ key, ms }) => ({ key, ms }))).toEqual([
      { key: "submit_to_ready", ms: 10000 },
      { key: "total", ms: 15000 },
    ]);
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
