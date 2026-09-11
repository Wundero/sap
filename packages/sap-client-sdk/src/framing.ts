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
 * [byte 9:   channel_index  (u8, only when flags & FRAME_HAS_CHANNEL)]
 * bytes 9+:  payload        (payload_length bytes)
 * ```
 */

/** Size in bytes of the fixed frame header (V1, no channel byte). */
export const FRAME_HEADER_SIZE = 9;

/** Size in bytes of the frame header when `FRAME_HAS_CHANNEL` is set (V2). */
export const FRAME_HEADER_SIZE_WITH_CHANNEL = 10;

/** Flag bit: frame carries an audio chunk. */
export const FRAME_AUDIO = 0x01;

/** Flag bit: frame marks the end of the stream. */
export const FRAME_EOS = 0x02;

/**
 * Flag bit: frame carries a `channel_index` byte between `flags` and the
 * payload (V2 framing). Byte-compatible with the Rust `sap-live-core`
 * contract: `payload_start = if flags & FLAG_HAS_CHANNEL != 0 { 10 } else { 9 }`.
 */
export const FRAME_HAS_CHANNEL = 0x04;

/** A parsed chunk frame from the binary wire protocol. */
export interface DecodedFrame {
  /** Monotonic sequence index for ordering/reordering. */
  sequenceIndex: number;
  /** Length of the payload in bytes (as declared in the header). */
  payloadLength: number;
  /** Bit flags (see {@link FRAME_AUDIO}, {@link FRAME_EOS}, {@link FRAME_HAS_CHANNEL}). */
  flags: number;
  /** Channel index (0 when `FRAME_HAS_CHANNEL` is unset — V1 frames). */
  channelIndex: number;
  /** Raw payload bytes. */
  payload: ArrayBuffer;
}

/**
 * Encode a chunk into a wire-format frame.
 *
 * When `channelIndex > 0` the `FRAME_HAS_CHANNEL` bit is set and a channel
 * byte is written at offset 9 (V2 framing, 10-byte header). When
 * `channelIndex === 0` the flag is NOT set and the frame is byte-identical to
 * the V1 9-byte-header format (channel 0 is the V1-degenerate case; callers
 * cannot opt into V2 framing for it).
 *
 * @param sequenceIndex Monotonic chunk sequence index (per channel).
 * @param payload Chunk payload bytes.
 * @param flags Bit flags (audio, EOS).
 * @param channelIndex Capture channel index. Default 0 (V1 framing).
 * @returns A new frame buffer of `headerSize + payload.byteLength` bytes
 *   (header is 10 bytes when `channelIndex > 0`, else 9).
 */
export function encodeFrame(
  sequenceIndex: number,
  payload: ArrayBuffer,
  flags: number,
  channelIndex = 0,
): ArrayBuffer {
  const hasChannel = channelIndex > 0;
  const headerSize = hasChannel ? FRAME_HEADER_SIZE_WITH_CHANNEL : FRAME_HEADER_SIZE;
  const frame = new ArrayBuffer(headerSize + payload.byteLength);
  const view = new DataView(frame);
  // DataView.setUint32 defaults to big-endian, matching the Rust wire format.
  view.setUint32(0, sequenceIndex);
  view.setUint32(4, payload.byteLength);
  view.setUint8(8, hasChannel ? flags | FRAME_HAS_CHANNEL : flags);
  if (hasChannel) view.setUint8(9, channelIndex);
  new Uint8Array(frame).set(new Uint8Array(payload), headerSize);
  return frame;
}

/**
 * Decode a wire-format frame (V1 or V2).
 *
 * @param buffer Frame bytes (header + payload).
 * @returns The parsed frame; `payload` is a copy (via `slice`) of the payload
 *   bytes. `channelIndex` is 0 for V1 frames (flag unset).
 * @throws Error if the buffer is shorter than the header (10 bytes when the
 *   `FRAME_HAS_CHANNEL` flag is set, else 9), or the declared payload length
 *   exceeds the remaining bytes.
 */
export function decodeFrame(buffer: ArrayBuffer): DecodedFrame {
  if (buffer.byteLength < FRAME_HEADER_SIZE) {
    throw new Error(`frame too short: need at least ${FRAME_HEADER_SIZE} bytes, got ${buffer.byteLength}`);
  }
  const view = new DataView(buffer);
  const sequenceIndex = view.getUint32(0);
  const payloadLength = view.getUint32(4);
  const flags = view.getUint8(8);
  const hasChannel = (flags & FRAME_HAS_CHANNEL) !== 0;
  if (hasChannel && buffer.byteLength < FRAME_HEADER_SIZE_WITH_CHANNEL) {
    throw new Error(
      `frame too short: need at least ${FRAME_HEADER_SIZE_WITH_CHANNEL} bytes with FRAME_HAS_CHANNEL, got ${buffer.byteLength}`,
    );
  }
  const headerSize = hasChannel ? FRAME_HEADER_SIZE_WITH_CHANNEL : FRAME_HEADER_SIZE;
  const channelIndex = hasChannel ? view.getUint8(9) : 0;
  const available = buffer.byteLength - headerSize;
  if (payloadLength > available) {
    throw new Error(`payload length ${payloadLength} exceeds remaining ${available} bytes`);
  }
  const payload = buffer.slice(headerSize, headerSize + payloadLength);
  return { sequenceIndex, payloadLength, flags, channelIndex, payload };
}
