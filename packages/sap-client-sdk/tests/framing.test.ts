import { describe, expect, test } from "bun:test";
import { decodeFrame, encodeFrame, FRAME_AUDIO, FRAME_EOS, FRAME_HEADER_SIZE } from "../src/framing";

describe("framing", () => {
  test("encode/decode roundtrip preserves all fields", () => {
    const payload = new TextEncoder().encode("hello world").buffer;
    const frame = encodeFrame(42, payload, FRAME_AUDIO);

    // Header must byte-match the Rust sap-live-core wire format:
    // [sequence_index u32 BE][payload_length u32 BE][flags u8]
    const view = new DataView(frame);
    expect(view.getUint32(0)).toBe(42);
    expect(view.getUint32(4)).toBe(payload.byteLength);
    expect(view.getUint8(8)).toBe(FRAME_AUDIO);
    expect(frame.byteLength).toBe(FRAME_HEADER_SIZE + payload.byteLength);

    const decoded = decodeFrame(frame);
    expect(decoded.sequenceIndex).toBe(42);
    expect(decoded.payloadLength).toBe(payload.byteLength);
    expect(decoded.flags).toBe(FRAME_AUDIO);
    expect(new Uint8Array(decoded.payload)).toEqual(new Uint8Array(payload));
  });

  test("encode/decode flags 0x01, 0x02 and 0x03", () => {
    for (const flags of [0x01, 0x02, 0x03]) {
      const frame = encodeFrame(1, new Uint8Array([1, 2, 3]).buffer, flags);
      const decoded = decodeFrame(frame);
      expect(decoded.flags).toBe(flags);
    }
  });

  test("empty payload roundtrip", () => {
    const frame = encodeFrame(0, new ArrayBuffer(0), FRAME_AUDIO);
    expect(frame.byteLength).toBe(FRAME_HEADER_SIZE);
    const decoded = decodeFrame(frame);
    expect(decoded.payload.byteLength).toBe(0);
    expect(decoded.payloadLength).toBe(0);
  });

  test("64KB payload roundtrip", () => {
    const payload = new Uint8Array(64 * 1024);
    for (let i = 0; i < payload.length; i++) payload[i] = (i * 31) % 256;
    const decoded = decodeFrame(encodeFrame(7, payload.buffer, FRAME_EOS));
    expect(decoded.payload.byteLength).toBe(64 * 1024);
    expect(decoded.flags).toBe(FRAME_EOS);
    expect(new Uint8Array(decoded.payload)).toEqual(payload);
  });
});
