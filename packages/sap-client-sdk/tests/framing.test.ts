import { describe, expect, test } from "bun:test";
import {
  decodeFrame,
  encodeFrame,
  FRAME_AUDIO,
  FRAME_EOS,
  FRAME_HAS_CHANNEL,
  FRAME_HEADER_SIZE,
  FRAME_HEADER_SIZE_WITH_CHANNEL,
} from "../src/framing";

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

  test("channel 0 omits the flag and stays V1 byte-identical", () => {
    const payload = new TextEncoder().encode("mono").buffer;
    const frame = encodeFrame(5, payload, FRAME_AUDIO, 0);
    expect(frame.byteLength).toBe(FRAME_HEADER_SIZE + payload.byteLength);
    const view = new DataView(frame);
    expect(view.getUint8(8)).toBe(FRAME_AUDIO);
    expect(view.getUint8(8) & FRAME_HAS_CHANNEL).toBe(0);
    const decoded = decodeFrame(frame);
    expect(decoded.channelIndex).toBe(0);
    expect(new Uint8Array(decoded.payload)).toEqual(new Uint8Array(payload));
  });

  test("channel > 0 sets the flag with a channel byte before the payload", () => {
    const payload = new TextEncoder().encode("stereo").buffer;
    const frame = encodeFrame(3, payload, FRAME_AUDIO, 3);
    expect(frame.byteLength).toBe(FRAME_HEADER_SIZE_WITH_CHANNEL + payload.byteLength);

    // Byte layout must match Rust sap-live-core:
    // [seq u32 BE][len u32 BE][flags u8 | FLAG_HAS_CHANNEL][channel u8][payload]
    const bytes = new Uint8Array(frame);
    expect(bytes[8]).toBe(FRAME_AUDIO | FRAME_HAS_CHANNEL);
    expect(bytes[9]).toBe(3);
    expect(new DataView(frame).getUint32(4)).toBe(payload.byteLength);
    expect(bytes.slice(10)).toEqual(new Uint8Array(payload));

    const decoded = decodeFrame(frame);
    expect(decoded.sequenceIndex).toBe(3);
    expect(decoded.channelIndex).toBe(3);
    expect(decoded.flags).toBe(FRAME_AUDIO | FRAME_HAS_CHANNEL);
    expect(new Uint8Array(decoded.payload)).toEqual(new Uint8Array(payload));
  });

  test("decode rejects a flagged frame shorter than 10 bytes", () => {
    const bytes = new Uint8Array(FRAME_HEADER_SIZE);
    const view = new DataView(bytes.buffer);
    view.setUint32(0, 0);
    view.setUint32(4, 0);
    view.setUint8(8, FRAME_AUDIO | FRAME_HAS_CHANNEL);
    expect(() => decodeFrame(bytes.buffer)).toThrow();
  });

  test("hand-built V2 bytes decode to the expected fields", () => {
    const payload = new Uint8Array([9, 8, 7]);
    const bytes = new Uint8Array(FRAME_HEADER_SIZE_WITH_CHANNEL + payload.length);
    const view = new DataView(bytes.buffer);
    view.setUint32(0, 12);
    view.setUint32(4, payload.length);
    view.setUint8(8, FRAME_EOS | FRAME_HAS_CHANNEL);
    view.setUint8(9, 2);
    bytes.set(payload, FRAME_HEADER_SIZE_WITH_CHANNEL);
    const decoded = decodeFrame(bytes.buffer);
    expect(decoded.sequenceIndex).toBe(12);
    expect(decoded.payloadLength).toBe(3);
    expect(decoded.channelIndex).toBe(2);
    expect(decoded.flags).toBe(FRAME_EOS | FRAME_HAS_CHANNEL);
    expect(new Uint8Array(decoded.payload)).toEqual(payload);
  });
});
