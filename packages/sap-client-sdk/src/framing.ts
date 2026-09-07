/**
 * Chunk frame wire format, byte-compatible with the Rust `sap-live-core` crate
 * (`crates/sap-live-core/src/chunk.rs`).
 *
 * Layout (all integers big-endian):
 *
 * ```
 * bytes 0-3: sequence_index (u32)
 * bytes 4-7: payload_length (u32)
 * byte  8:   flags          (u8)
 * bytes 9+:  payload        (payload_length bytes)
 * ```
 */

/** Size in bytes of the fixed frame header. */
export const FRAME_HEADER_SIZE = 9;

/** Flag bit: frame carries an audio chunk. */
export const FRAME_AUDIO = 0x01;

/** Flag bit: frame marks the end of the stream. */
export const FRAME_EOS = 0x02;

/** A parsed chunk frame from the binary wire protocol. */
export interface DecodedFrame {
  /** Monotonic sequence index for ordering/reordering. */
  sequenceIndex: number;
  /** Length of the payload in bytes (as declared in the header). */
  payloadLength: number;
  /** Bit flags (see {@link FRAME_AUDIO}, {@link FRAME_EOS}). */
  flags: number;
  /** Raw payload bytes. */
  payload: ArrayBuffer;
}

/**
 * Encode a chunk into a wire-format frame.
 *
 * @param sequenceIndex Monotonic chunk sequence index.
 * @param payload Chunk payload bytes.
 * @param flags Bit flags (audio, EOS).
 * @returns A new frame buffer of `FRAME_HEADER_SIZE + payload.byteLength` bytes.
 */
export function encodeFrame(sequenceIndex: number, payload: ArrayBuffer, flags: number): ArrayBuffer {
  const frame = new ArrayBuffer(FRAME_HEADER_SIZE + payload.byteLength);
  const view = new DataView(frame);
  // DataView.setUint32 defaults to big-endian, matching the Rust wire format.
  view.setUint32(0, sequenceIndex);
  view.setUint32(4, payload.byteLength);
  view.setUint8(8, flags);
  new Uint8Array(frame).set(new Uint8Array(payload), FRAME_HEADER_SIZE);
  return frame;
}

/**
 * Decode a wire-format frame.
 *
 * @param buffer Frame bytes (header + payload).
 * @returns The parsed frame; `payload` is a copy (via `slice`) of the payload bytes.
 * @throws Error if the buffer is shorter than the header, or the declared
 *   payload length exceeds the remaining bytes.
 */
export function decodeFrame(buffer: ArrayBuffer): DecodedFrame {
  if (buffer.byteLength < FRAME_HEADER_SIZE) {
    throw new Error(`frame too short: need at least ${FRAME_HEADER_SIZE} bytes, got ${buffer.byteLength}`);
  }
  const view = new DataView(buffer);
  const sequenceIndex = view.getUint32(0);
  const payloadLength = view.getUint32(4);
  const flags = view.getUint8(8);
  const available = buffer.byteLength - FRAME_HEADER_SIZE;
  if (payloadLength > available) {
    throw new Error(`payload length ${payloadLength} exceeds remaining ${available} bytes`);
  }
  const payload = buffer.slice(FRAME_HEADER_SIZE, FRAME_HEADER_SIZE + payloadLength);
  return { sequenceIndex, payloadLength, flags, payload };
}
