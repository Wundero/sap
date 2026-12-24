/**
 * Upload wire frames shared by WebSocket and HTTP transports.
 *
 * Layout (big-endian):
 *   [stream_id: u16][channel_index: u16][sequence_index: u64]
 *   [payload_length: u32][sha256: 32 bytes][payload]
 */

import { decodeFrame } from "./framing";

export const UPLOAD_HEADER_SIZE = 48;

export interface UploadFrameInput {
  streamId?: number;
  channelIndex?: number;
  sequenceIndex: number;
  payload: ArrayBuffer | Uint8Array;
}

export interface DecodedUploadFrame {
  streamId: number;
  channelIndex: number;
  sequenceIndex: number;
  payloadLength: number;
  checksum: Uint8Array;
  payload: ArrayBuffer;
}

function payloadBytes(payload: ArrayBuffer | Uint8Array): Uint8Array {
  return payload instanceof Uint8Array
    ? new Uint8Array(payload.buffer, payload.byteOffset, payload.byteLength)
    : new Uint8Array(payload);
}

export async function sha256(bytes: Uint8Array): Promise<Uint8Array> {
  const copy = new Uint8Array(bytes.byteLength);
  copy.set(bytes);
  const digest = await crypto.subtle.digest("SHA-256", copy.buffer);
  return new Uint8Array(digest);
}

export function hex(bytes: Uint8Array): string {
  return [...bytes].map((byte) => byte.toString(16).padStart(2, "0")).join("");
}

export async function encodeUploadFrame(input: UploadFrameInput): Promise<ArrayBuffer> {
  const payload = payloadBytes(input.payload);
  const checksum = await sha256(payload);
  const frame = new Uint8Array(UPLOAD_HEADER_SIZE + payload.byteLength);
  const view = new DataView(frame.buffer);
  view.setUint16(0, input.streamId ?? 0);
  view.setUint16(2, input.channelIndex ?? 0);
  view.setBigUint64(4, BigInt(input.sequenceIndex));
  view.setUint32(12, payload.byteLength);
  frame.set(checksum, 16);
  frame.set(payload, UPLOAD_HEADER_SIZE);
  return frame.buffer;
}

export async function decodeUploadFrame(buffer: ArrayBuffer): Promise<DecodedUploadFrame> {
  if (buffer.byteLength < UPLOAD_HEADER_SIZE) {
    throw new Error(`upload frame too short: need ${UPLOAD_HEADER_SIZE} bytes`);
  }
  const view = new DataView(buffer);
  const streamId = view.getUint16(0);
  const channelIndex = view.getUint16(2);
  const sequenceIndex = Number(view.getBigUint64(4));
  const payloadLength = view.getUint32(12);
  const checksum = new Uint8Array(buffer, 16, 32).slice();
  const payload = buffer.slice(UPLOAD_HEADER_SIZE);
  if (payload.byteLength !== payloadLength) {
    throw new Error("upload frame payload length does not match header");
  }
  const actual = await sha256(new Uint8Array(payload));
  if (actual.length !== checksum.length || actual.some((byte, index) => byte !== checksum[index])) {
    throw new Error("upload frame checksum mismatch");
  }
  return {
    streamId,
    channelIndex,
    sequenceIndex,
    payloadLength,
    checksum,
    payload,
  };
}

/** Converts the durable local capture frame into the server upload frame. */
export async function uploadFrameFromLocalFrame(
  localFrame: ArrayBuffer,
  streamId = 0,
): Promise<ArrayBuffer> {
  const decoded = decodeFrame(localFrame);
  return encodeUploadFrame({
    streamId,
    channelIndex: decoded.channelIndex,
    sequenceIndex: decoded.sequenceIndex,
    payload: decoded.payload,
  });
}
