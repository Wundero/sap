import { expect, test } from "bun:test";
import { encodeFrame, FRAME_AUDIO } from "../src/framing";
import {
  decodeUploadFrame,
  encodeUploadFrame,
  uploadFrameFromLocalFrame,
  UPLOAD_HEADER_SIZE,
} from "../src/upload-frame";

test("upload frame round-trips checksum and metadata", async () => {
  const payload = new TextEncoder().encode("audio bytes");
  const wire = await encodeUploadFrame({
    streamId: 4,
    channelIndex: 2,
    sequenceIndex: 9,
    payload,
  });
  expect(wire.byteLength).toBe(UPLOAD_HEADER_SIZE + payload.byteLength);
  const decoded = await decodeUploadFrame(wire);
  expect(decoded.streamId).toBe(4);
  expect(decoded.channelIndex).toBe(2);
  expect(decoded.sequenceIndex).toBe(9);
  expect([...new Uint8Array(decoded.payload)]).toEqual([...payload]);
});

test("upload frame rejects corrupted checksum", async () => {
  const wire = await encodeUploadFrame({ sequenceIndex: 0, payload: new Uint8Array([1, 2, 3]) });
  new Uint8Array(wire)[16] ^= 1;
  await expect(decodeUploadFrame(wire)).rejects.toThrow("checksum mismatch");
});

test("local capture frame converts to server upload frame", async () => {
  const local = encodeFrame(5, new Uint8Array([7, 8]).buffer, FRAME_AUDIO, 3);
  const wire = await uploadFrameFromLocalFrame(local);
  const decoded = await decodeUploadFrame(wire);
  expect(decoded.sequenceIndex).toBe(5);
  expect(decoded.channelIndex).toBe(3);
  expect([...new Uint8Array(decoded.payload)]).toEqual([7, 8]);
});
