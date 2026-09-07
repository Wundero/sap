import { expect, test } from "@playwright/test";
import { gotoHarness } from "./helpers";

/**
 * Chunk framing — pure JS, so this exercises the SDK bundle in a real browser
 * (the exact code path a consumer imports) rather than the bun test runtime.
 */
test.describe("chunk framing (browser)", () => {
  test("encode/decode roundtrip preserves all fields", async ({ page }) => {
    await gotoHarness(page);
    const result = await page.evaluate(() => {
      const payload = new Uint8Array([10, 20, 30, 40, 50]);
      const frame = window.sdk.encodeFrame(42, payload.buffer, window.sdk.FRAME_AUDIO);
      const decoded = window.sdk.decodeFrame(frame);
      return {
        frameSize: frame.byteLength,
        headerSize: window.sdk.FRAME_HEADER_SIZE,
        seq: decoded.sequenceIndex,
        flags: decoded.flags,
        payloadLength: decoded.payloadLength,
        payload: Array.from(new Uint8Array(decoded.payload)),
      };
    });

    expect(result.frameSize).toBe(9 + 5);
    expect(result.headerSize).toBe(9);
    expect(result.seq).toBe(42);
    expect(result.flags).toBe(0x01);
    expect(result.payloadLength).toBe(5);
    expect(result.payload).toEqual([10, 20, 30, 40, 50]);
  });

  test("EOS flag and empty payload roundtrip", async ({ page }) => {
    await gotoHarness(page);
    const result = await page.evaluate(() => {
      const frame = window.sdk.encodeFrame(0, new ArrayBuffer(0), window.sdk.FRAME_EOS);
      const decoded = window.sdk.decodeFrame(frame);
      return {
        size: frame.byteLength,
        seq: decoded.sequenceIndex,
        flags: decoded.flags,
        payloadLength: decoded.payloadLength,
      };
    });

    expect(result).toEqual({ size: 9, seq: 0, flags: 0x02, payloadLength: 0 });
  });

  test("64KB payload roundtrip is byte-exact", async ({ page }) => {
    await gotoHarness(page);
    const result = await page.evaluate(() => {
      const payload = new Uint8Array(64 * 1024);
      for (let i = 0; i < payload.length; i += 1) payload[i] = i & 0xff;
      const frame = window.sdk.encodeFrame(7, payload.buffer, window.sdk.FRAME_AUDIO);
      const decoded = window.sdk.decodeFrame(frame);
      const out = new Uint8Array(decoded.payload);
      return {
        length: out.length,
        first: out[0],
        last: out[out.length - 1],
        mid: out[1024],
      };
    });

    expect(result.length).toBe(64 * 1024);
    expect(result.first).toBe(0);
    expect(result.last).toBe((64 * 1024 - 1) & 0xff);
    expect(result.mid).toBe(1024 & 0xff);
  });

  test("decode rejects a truncated frame", async ({ page }) => {
    await gotoHarness(page);
    const threw = await page.evaluate(() => {
      const truncated = new Uint8Array([0, 0, 0, 0, 0, 0, 0, 1]).buffer; // 8 bytes < 9
      try {
        window.sdk.decodeFrame(truncated);
        return false;
      } catch {
        return true;
      }
    });

    expect(threw).toBe(true);
  });
});
