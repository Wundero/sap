use thiserror::Error;

/// Errors that can occur during chunk frame parsing.
#[derive(Debug, Error)]
pub enum ChunkError {
    /// The input data is too short to contain a valid frame header.
    #[error("frame too short: need at least 9 bytes, got {0}")]
    TooShort(usize),
    /// The declared payload length exceeds the available data.
    #[error("payload length {declared} exceeds remaining data {available}")]
    PayloadMismatch {
        /// The payload length declared in the frame header.
        declared: u32,
        /// The number of bytes actually available.
        available: usize,
    },
}

/// Bit flag constants for chunk frame flags byte.
pub const FLAG_AUDIO_CHUNK: u8 = 0x01;
/// End-of-stream flag: set when this is the final chunk.
pub const FLAG_END_OF_STREAM: u8 = 0x02;
/// Channel-present flag: when set, a `channel_index: u8` byte follows `flags`.
///
/// V1 (Phase 17) frames do not set this flag and are parsed as channel `0`.
pub const FLAG_HAS_CHANNEL: u8 = 0x04;

/// Size in bytes of the fixed (V1) frame header.
pub const FRAME_HEADER_SIZE: usize = 9;
/// Size in bytes of the header when [`FLAG_HAS_CHANNEL`] is set.
pub const FRAME_HEADER_SIZE_WITH_CHANNEL: usize = 10;

/// A parsed chunk frame from the binary wire protocol.
///
/// Wire format:
///
/// ```text
/// [sequence_index: u32 BE][payload_length: u32 BE][flags: u8][channel_index: u8?][payload: bytes...]
/// ```
///
/// The optional `channel_index` byte is present only when [`FLAG_HAS_CHANNEL`]
/// is set; when absent the frame is a V1 frame and `channel_index` defaults to
/// `0`. `payload_length` counts payload bytes only, excluding the channel byte.
#[derive(Debug, Clone, PartialEq)]
pub struct ChunkFrame {
    /// Monotonic sequence index for ordering/reordering.
    pub sequence_index: u32,
    /// Length of the payload in bytes (as declared in the header).
    pub payload_length: u32,
    /// Bit flags (`FLAG_AUDIO_CHUNK`, `FLAG_END_OF_STREAM`, `FLAG_HAS_CHANNEL`).
    pub flags: u8,
    /// Zero-based channel index within the stream (`0` for V1 frames).
    pub channel_index: u8,
    /// Raw payload bytes.
    pub payload: Vec<u8>,
}

impl ChunkFrame {
    /// Check if this frame is an audio chunk.
    #[must_use]
    pub fn is_audio(&self) -> bool {
        self.flags & FLAG_AUDIO_CHUNK != 0
    }

    /// Check if this is the end-of-stream marker.
    #[must_use]
    pub fn is_end_of_stream(&self) -> bool {
        self.flags & FLAG_END_OF_STREAM != 0
    }

    /// Check if the frame explicitly carried a channel index.
    #[must_use]
    pub fn has_channel(&self) -> bool {
        self.flags & FLAG_HAS_CHANNEL != 0
    }
}

/// Parse a single chunk frame from raw bytes.
///
/// Returns the parsed frame and the number of bytes consumed. V1 frames (no
/// [`FLAG_HAS_CHANNEL`]) parse as channel `0`; V2 frames read the channel byte.
///
/// # Errors
///
/// Returns [`ChunkError::TooShort`] if the data is shorter than the header for
/// the frame's flags (9 bytes, or 10 when `FLAG_HAS_CHANNEL` is set).
/// Returns [`ChunkError::PayloadMismatch`] if the declared payload length
/// exceeds the remaining data after the header.
pub fn parse_frame(data: &[u8]) -> Result<(ChunkFrame, usize), ChunkError> {
    if data.len() < FRAME_HEADER_SIZE {
        return Err(ChunkError::TooShort(data.len()));
    }

    let sequence_index = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    let payload_length = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let flags = data[8];

    let (channel_index, payload_start) = if flags & FLAG_HAS_CHANNEL != 0 {
        if data.len() < FRAME_HEADER_SIZE_WITH_CHANNEL {
            return Err(ChunkError::TooShort(data.len()));
        }
        (data[9], FRAME_HEADER_SIZE_WITH_CHANNEL)
    } else {
        (0, FRAME_HEADER_SIZE)
    };

    let payload_end = payload_start + payload_length as usize;
    if payload_end > data.len() {
        return Err(ChunkError::PayloadMismatch {
            declared: payload_length,
            available: data.len() - payload_start,
        });
    }

    let payload = data[payload_start..payload_end].to_vec();

    Ok((
        ChunkFrame {
            sequence_index,
            payload_length,
            flags,
            channel_index,
            payload,
        },
        payload_end,
    ))
}

/// Reorder a collection of chunk frames by sequence index and concatenate their
/// payloads, grouped by channel.
///
/// Frames are grouped by [`ChunkFrame::channel_index`]; within each channel they
/// are sorted by sequence index and de-duplicated (first occurrence kept).
/// Channels are concatenated in ascending channel order, so a single-channel
/// input is byte-identical to a flat reorder. Frames from different channels are
/// never interleaved.
#[must_use]
pub fn reorder_chunks(chunks: Vec<ChunkFrame>) -> Vec<u8> {
    let mut by_channel: std::collections::BTreeMap<u8, Vec<ChunkFrame>> =
        std::collections::BTreeMap::new();
    for chunk in chunks {
        by_channel
            .entry(chunk.channel_index)
            .or_default()
            .push(chunk);
    }

    let mut out = Vec::new();
    for mut channel_chunks in by_channel.into_values() {
        channel_chunks.sort_by_key(|c| c.sequence_index);
        channel_chunks.dedup_by_key(|c| c.sequence_index);
        out.extend(channel_flat_payloads(channel_chunks));
    }
    out
}

/// Reorder a single channel's frames by sequence index and concatenate payloads.
///
/// Frames whose `channel_index` does not match `channel` are ignored. Duplicate
/// sequence indices are handled idempotently (first occurrence kept).
#[must_use]
pub fn reorder_channel(chunks: Vec<ChunkFrame>, channel: u8) -> Vec<u8> {
    let mut selected: Vec<ChunkFrame> = chunks
        .into_iter()
        .filter(|c| c.channel_index == channel)
        .collect();
    selected.sort_by_key(|c| c.sequence_index);
    selected.dedup_by_key(|c| c.sequence_index);
    channel_flat_payloads(selected)
}

fn channel_flat_payloads(chunks: Vec<ChunkFrame>) -> Vec<u8> {
    chunks.into_iter().flat_map(|c| c.payload).collect()
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;

    fn make_frame(seq: u32, payload: &[u8], flags: u8) -> Vec<u8> {
        let mut data = Vec::with_capacity(FRAME_HEADER_SIZE + payload.len());
        data.extend_from_slice(&seq.to_be_bytes());
        data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        data.push(flags);
        data.extend_from_slice(payload);
        data
    }

    fn make_channel_frame(seq: u32, channel: u8, payload: &[u8], flags: u8) -> Vec<u8> {
        let mut data = Vec::with_capacity(FRAME_HEADER_SIZE_WITH_CHANNEL + payload.len());
        data.extend_from_slice(&seq.to_be_bytes());
        data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        data.push(flags | FLAG_HAS_CHANNEL);
        data.push(channel);
        data.extend_from_slice(payload);
        data
    }

    fn frame_at(seq: u32, channel: u8, payload: &[u8]) -> ChunkFrame {
        ChunkFrame {
            sequence_index: seq,
            payload_length: payload.len() as u32,
            flags: FLAG_AUDIO_CHUNK,
            channel_index: channel,
            payload: payload.to_vec(),
        }
    }

    #[test]
    fn parse_single_frame() {
        let payload = b"hello";
        let data = make_frame(0, payload, FLAG_AUDIO_CHUNK);
        let (frame, consumed) = parse_frame(&data).unwrap();
        assert_eq!(frame.sequence_index, 0);
        assert_eq!(frame.payload, payload);
        assert!(frame.is_audio());
        assert!(!frame.is_end_of_stream());
        assert_eq!(consumed, data.len());
    }

    #[test]
    fn parse_end_of_stream() {
        let data = make_frame(42, b"done", FLAG_END_OF_STREAM);
        let (frame, _) = parse_frame(&data).unwrap();
        assert_eq!(frame.sequence_index, 42);
        assert!(!frame.is_audio());
        assert!(frame.is_end_of_stream());
    }

    #[test]
    fn parse_combined_flags() {
        let data = make_frame(1, b"last audio", FLAG_AUDIO_CHUNK | FLAG_END_OF_STREAM);
        let (frame, _) = parse_frame(&data).unwrap();
        assert!(frame.is_audio());
        assert!(frame.is_end_of_stream());
    }

    #[test]
    fn parse_v1_frame_defaults_to_channel_zero() {
        let data = make_frame(7, b"mono", FLAG_AUDIO_CHUNK);
        let (frame, consumed) = parse_frame(&data).unwrap();
        assert_eq!(frame.channel_index, 0);
        assert!(!frame.has_channel());
        assert_eq!(consumed, data.len());
    }

    #[test]
    fn parse_channel_frame_reads_channel_byte() {
        let data = make_channel_frame(3, 2, b"stereo", FLAG_AUDIO_CHUNK);
        let (frame, consumed) = parse_frame(&data).unwrap();
        assert_eq!(frame.sequence_index, 3);
        assert_eq!(frame.channel_index, 2);
        assert!(frame.has_channel());
        assert_eq!(frame.payload, b"stereo");
        assert_eq!(frame.payload_length, 6);
        assert_eq!(consumed, data.len());
        assert_eq!(consumed, FRAME_HEADER_SIZE_WITH_CHANNEL + 6);
    }

    #[test]
    fn parse_channel_flag_without_channel_byte_is_too_short() {
        let data = make_channel_frame(0, 1, b"", FLAG_AUDIO_CHUNK);
        let truncated = &data[..FRAME_HEADER_SIZE];
        assert!(matches!(
            parse_frame(truncated),
            Err(ChunkError::TooShort(9))
        ));
    }

    #[test]
    fn flag_has_channel_roundtrip() {
        let data = make_channel_frame(0, 5, b"x", FLAG_AUDIO_CHUNK);
        let (frame, _) = parse_frame(&data).unwrap();
        assert_eq!(frame.flags & FLAG_HAS_CHANNEL, FLAG_HAS_CHANNEL);
        assert_eq!(frame.flags & FLAG_AUDIO_CHUNK, FLAG_AUDIO_CHUNK);
    }

    #[test]
    fn parse_too_short() {
        let result = parse_frame(&[0u8; 5]);
        assert!(result.is_err());
    }

    #[test]
    fn parse_payload_mismatch() {
        let mut data = Vec::new();
        data.extend_from_slice(&0u32.to_be_bytes());
        data.extend_from_slice(&100u32.to_be_bytes()); // claim 100 bytes
        data.push(0); // flags
        data.extend_from_slice(b"short"); // only 5 bytes
        let result = parse_frame(&data);
        assert!(result.is_err());
    }

    #[test]
    fn reorder_chunks_sorts_and_concatenates() {
        let frames = vec![
            frame_at(2, 0, b"c"),
            frame_at(0, 0, b"a"),
            frame_at(1, 0, b"b"),
        ];
        assert_eq!(reorder_chunks(frames), b"abc");
    }

    #[test]
    fn reorder_chunks_dedup_idempotent() {
        let frames = vec![
            frame_at(0, 0, b"a"),
            frame_at(0, 0, b"X"),
            frame_at(1, 0, b"b"),
        ];
        assert_eq!(reorder_chunks(frames), b"ab");
    }

    #[test]
    fn reorder_chunks_never_interleaves_channels() {
        let frames = vec![
            frame_at(1, 0, b"b"),
            frame_at(0, 1, b"x"),
            frame_at(0, 0, b"a"),
            frame_at(1, 1, b"y"),
        ];
        // Channel 0 payloads first (in seq order), then channel 1.
        assert_eq!(reorder_chunks(frames), b"abxy");
    }

    #[test]
    fn reorder_channel_selects_only_that_channel() {
        let frames = vec![
            frame_at(1, 0, b"b"),
            frame_at(0, 1, b"x"),
            frame_at(0, 0, b"a"),
            frame_at(1, 1, b"y"),
        ];
        assert_eq!(reorder_channel(frames.clone(), 0), b"ab");
        assert_eq!(reorder_channel(frames, 1), b"xy");
    }
}
