import { describe, expect, test } from "bun:test";
import { encodeWav } from "./media";

describe("encodeWav", () => {
  test("writes a mono 16-bit PCM WAV header and clamped samples", async () => {
    const blob = encodeWav(new Float32Array([0, 1, -1]), 16_000);
    expect(blob.type).toBe("audio/wav");
    expect(blob.size).toBe(44 + 6);
    const view = new DataView(await blob.arrayBuffer());
    const text = (start: number, length: number) =>
      String.fromCharCode(...new Uint8Array(view.buffer, start, length));
    expect(text(0, 4)).toBe("RIFF");
    expect(text(8, 4)).toBe("WAVE");
    expect(view.getUint32(24, true)).toBe(16_000);
    expect(view.getUint16(22, true)).toBe(1);
    expect(view.getUint16(34, true)).toBe(16);
    expect(view.getUint32(40, true)).toBe(6);
    expect(view.getInt16(44, true)).toBe(0);
    expect(view.getInt16(46, true)).toBe(32767);
    expect(view.getInt16(48, true)).toBe(-32768);
  });
});
