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

/// A parsed chunk frame from the binary wire protocol.
///
/// Wire format: `[sequence_index: u32 BE][payload_length: u32 BE][flags: u8][payload: bytes...]`
#[derive(Debug, Clone, PartialEq)]
pub struct ChunkFrame {
    /// Monotonic sequence index for ordering/reordering.
    pub sequence_index: u32,
    /// Length of the payload in bytes (as declared in the header).
    pub payload_length: u32,
    /// Bit flags (`FLAG_AUDIO_CHUNK`, `FLAG_END_OF_STREAM`).
    pub flags: u8,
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
}

/// Parse a single chunk frame from raw bytes.
///
/// Returns the parsed frame and the number of bytes consumed.
///
/// # Errors
///
/// Returns [`ChunkError::TooShort`] if the data is less than 9 bytes.
/// Returns [`ChunkError::PayloadMismatch`] if the declared payload length
/// exceeds the remaining data after the header.
pub fn parse_frame(data: &[u8]) -> Result<(ChunkFrame, usize), ChunkError> {
    if data.len() < 9 {
        return Err(ChunkError::TooShort(data.len()));
    }

    let sequence_index = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    let payload_length = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let flags = data[8];

    let payload_start = 9;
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
            payload,
        },
        payload_end,
    ))
}

/// Reorder a collection of chunk frames by sequence index and concatenate their
/// payloads.
///
/// Handles duplicate sequence indices idempotently (keeps first occurrence).
#[must_use]
pub fn reorder_chunks(chunks: Vec<ChunkFrame>) -> Vec<u8> {
    let mut sorted: Vec<ChunkFrame> = chunks;
    sorted.sort_by_key(|c| c.sequence_index);
    sorted.dedup_by_key(|c| c.sequence_index);
    sorted.into_iter().flat_map(|c| c.payload).collect()
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;

    fn make_frame(seq: u32, payload: &[u8], flags: u8) -> Vec<u8> {
        let mut data = Vec::with_capacity(9 + payload.len());
        data.extend_from_slice(&seq.to_be_bytes());
        data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        data.push(flags);
        data.extend_from_slice(payload);
        data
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
            ChunkFrame {
                sequence_index: 2,
                payload_length: 2,
                flags: 0,
                payload: b"c".to_vec(),
            },
            ChunkFrame {
                sequence_index: 0,
                payload_length: 1,
                flags: 0,
                payload: b"a".to_vec(),
            },
            ChunkFrame {
                sequence_index: 1,
                payload_length: 1,
                flags: 0,
                payload: b"b".to_vec(),
            },
        ];
        let result = reorder_chunks(frames);
        assert_eq!(result, b"abc");
    }

    #[test]
    fn reorder_chunks_dedup_idempotent() {
        let frames = vec![
            ChunkFrame {
                sequence_index: 0,
                payload_length: 1,
                flags: 0,
                payload: b"a".to_vec(),
            },
            ChunkFrame {
                sequence_index: 0,
                payload_length: 1,
                flags: 0,
                payload: b"X".to_vec(),
            }, // duplicate
            ChunkFrame {
                sequence_index: 1,
                payload_length: 1,
                flags: 0,
                payload: b"b".to_vec(),
            },
        ];
        let result = reorder_chunks(frames);
        assert_eq!(result, b"ab"); // first occurrence kept
    }
}
