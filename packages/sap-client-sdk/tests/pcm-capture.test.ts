import { expect, test } from "bun:test";
import { LinearResampler, PcmAudioCapture } from "../src/pcm-capture";

test("resampler converts 48k to 16k across chunk boundaries", () => {
  const resampler = new LinearResampler(48_000, 16_000);
  const first = resampler.process(Float32Array.of(0, 1, 2, 3, 4, 5));
  const second = resampler.process(Float32Array.of(6, 7, 8, 9, 10, 11));
  const all = [...first, ...second];
  expect(all.length).toBe(4);
  expect(all[0]).toBeCloseTo(0, 5);
  expect(all[1]).toBeCloseTo(3, 5);
  expect(all[2]).toBeCloseTo(6, 5);
});

test("resampler preserves fractional phase between chunks", () => {
  const resampler = new LinearResampler(44_100, 16_000);
  const input = Float32Array.from({ length: 1024 }, (_, index) => index / 1024);
  const output = resampler.process(input);
  expect(output.length).toBeGreaterThan(300);
  expect(output[0]).toBeLessThan(0.01);
  expect(output.at(-1)).toBeGreaterThan(0.7);
});


test("PCM capture closes its AudioContext when start fails", async () => {
  let closed = 0;
  class FailingAudioContext {
    public readonly sampleRate = 48_000;
    public readonly destination = {};
    public async resume(): Promise<void> {}
    public createMediaStreamSource(): never {
      throw new Error("source failed");
    }
    public async close(): Promise<void> {
      closed += 1;
    }
  }
  const originalWindow = (globalThis as { window?: unknown }).window;
  (globalThis as { window?: unknown }).window = { AudioContext: FailingAudioContext };
  try {
    const capture = new PcmAudioCapture({} as MediaStream, () => {});
    await expect(capture.start()).rejects.toThrow("source failed");
    expect(closed).toBe(1);
  } finally {
    if (originalWindow === undefined) delete (globalThis as { window?: unknown }).window;
    else (globalThis as { window?: unknown }).window = originalWindow;
  }
});
