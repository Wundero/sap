//! Raw-PCM audio window extraction from a session's continuous recording file.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::Context;

/// Bytes per mono 16-bit sample. Every PCM frame is 2 bytes.
const BYTES_PER_SAMPLE: u64 = 2;

/// Build the on-disk path of one correction track's recording file.
///
/// Layout: `<base_path>/live/<session_id>/<stream_id>/<channel>.raw`.
#[must_use]
pub fn build_recording_path(
    base_path: &Path,
    session_id: &str,
    stream_id: &str,
    channel: u8,
) -> PathBuf {
    base_path
        .join("live")
        .join(session_id)
        .join(stream_id)
        .join(format!("{channel}.raw"))
}

/// Map a timestamp (seconds) to its byte offset within the recording file.
///
/// Truncating cast: the plan requires `byte_offset = ts * sample_rate * channels * 2`
/// with floor semantics, so fractional-byte offsets are dropped.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn timestamp_to_byte_offset(timestamp: f64, bytes_per_second: u64) -> u64 {
    (timestamp.max(0.0) * bytes_per_second as f64) as u64
}

/// Extract a raw-PCM window `[start_ts, end_ts)` from a recording file.
///
/// Synchronous `std::fs` based extraction. Negative timestamps are clamped to
/// `0.0`. If the file ends before `end_byte`, the bytes actually available are
/// returned (the recording may still be in progress). A reversed or empty
/// window yields an empty `Vec`.
///
/// # Errors
///
/// Returns an error if the recording file is missing (`"recording not found"`)
/// or if opening, seeking, or reading fails for any other IO reason.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn extract_audio_window(
    recording_path: &Path,
    start_ts: f64,
    end_ts: f64,
    sample_rate: u32,
    channels: u16,
) -> anyhow::Result<Vec<u8>> {
    let bytes_per_second = u64::from(sample_rate) * u64::from(channels) * BYTES_PER_SAMPLE;
    let start_byte = timestamp_to_byte_offset(start_ts, bytes_per_second);
    let end_byte = timestamp_to_byte_offset(end_ts, bytes_per_second);

    if start_byte >= end_byte {
        return Ok(Vec::new());
    }

    let mut file = match std::fs::File::open(recording_path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!("recording not found: {}", recording_path.display());
        }
        Err(err) => {
            return Err(err).with_context(|| {
                format!("failed to open recording: {}", recording_path.display())
            });
        }
    };

    file.seek(SeekFrom::Start(start_byte))
        .with_context(|| format!("failed to seek recording: {}", recording_path.display()))?;

    let mut window = file.take(end_byte - start_byte);
    let mut buffer = Vec::new();
    window
        .read_to_end(&mut buffer)
        .with_context(|| format!("failed to read recording: {}", recording_path.display()))?;

    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const SAMPLE_RATE: u32 = 16_000;
    const CHANNELS: u16 = 1;
    /// 16 kHz mono 16-bit PCM: 32 000 bytes per second.
    const BYTES_PER_SECOND: usize = 32_000;
    /// Test pattern: two repeating bytes, so every even offset is `0xAB`.
    const PATTERN: [u8; 2] = [0xAB, 0xCD];

    /// Write a synthetic 5-second recording into `{dir}/live/{session_id}/0/0.raw`.
    fn write_recording(dir: &tempfile::TempDir, session_id: &str, data: &[u8]) -> PathBuf {
        let path = build_recording_path(dir.path(), session_id, "0", 0);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, data).unwrap();
        path
    }

    /// A 5-second buffer (160 000 bytes) of the repeating 2-byte pattern.
    fn five_second_buffer() -> Vec<u8> {
        (0..BYTES_PER_SECOND * 5)
            .map(|i| PATTERN[i % PATTERN.len()])
            .collect()
    }

    #[test]
    fn test_build_recording_path() {
        let base = Path::new("/mnt/audio");
        assert_eq!(
            build_recording_path(base, "sess-123", "0", 0),
            PathBuf::from("/mnt/audio/live/sess-123/0/0.raw")
        );
    }

    #[test]
    fn test_extract_full_window() {
        let dir = tempdir().unwrap();
        let data = five_second_buffer();
        let path = write_recording(&dir, "sess-full", &data);

        let result = extract_audio_window(&path, 1.0, 3.0, SAMPLE_RATE, CHANNELS).unwrap();

        // 2 s * 32 000 bytes/s = 64 000 bytes, from byte offset 32 000.
        assert_eq!(result.len(), 64_000);
        assert_eq!(result, data[32_000..96_000]);
    }

    #[test]
    fn test_extract_from_start() {
        let dir = tempdir().unwrap();
        let data = five_second_buffer();
        let path = write_recording(&dir, "sess-start", &data);

        let result = extract_audio_window(&path, 0.0, 1.0, SAMPLE_RATE, CHANNELS).unwrap();

        assert_eq!(result, data[..BYTES_PER_SECOND]);
    }

    #[test]
    fn test_extract_to_end_clamp() {
        let dir = tempdir().unwrap();
        let data = five_second_buffer();
        let path = write_recording(&dir, "sess-clamp", &data);

        let result = extract_audio_window(&path, 1.0, 100.0, SAMPLE_RATE, CHANNELS).unwrap();

        // File ends early: return available bytes only, no error.
        assert_eq!(result.len(), data.len() - BYTES_PER_SECOND);
        assert_eq!(result, data[BYTES_PER_SECOND..]);
    }

    #[test]
    fn test_extract_zero_length() {
        let dir = tempdir().unwrap();
        let data = five_second_buffer();
        let path = write_recording(&dir, "sess-zero", &data);

        let result = extract_audio_window(&path, 2.0, 2.0, SAMPLE_RATE, CHANNELS).unwrap();

        assert!(result.is_empty());
    }

    #[test]
    fn test_extract_negative_start_clamp() {
        let dir = tempdir().unwrap();
        let data = five_second_buffer();
        let path = write_recording(&dir, "sess-neg", &data);

        let result = extract_audio_window(&path, -1.0, 1.0, SAMPLE_RATE, CHANNELS).unwrap();

        // Negative start clamps to 0.0: first 32 000 bytes.
        assert_eq!(result.len(), BYTES_PER_SECOND);
        assert_eq!(result, data[..BYTES_PER_SECOND]);
    }

    #[test]
    fn test_extract_file_not_found() {
        let dir = tempdir().unwrap();
        let path = build_recording_path(dir.path(), "sess-missing", "0", 0);

        let result = extract_audio_window(&path, 0.0, 1.0, SAMPLE_RATE, CHANNELS);

        assert!(result.is_err());
        let message = format!("{:#}", result.unwrap_err());
        assert!(message.contains("not found"), "message: {message}");
    }

    #[test]
    fn test_byte_offset_calculation() {
        let dir = tempdir().unwrap();
        let data = five_second_buffer();
        let path = write_recording(&dir, "sess-offset", &data);

        // 1.5 s * 32 000 bytes/s = byte offset 48 000; 0.5 s window = 16 000 bytes.
        let result = extract_audio_window(&path, 1.5, 2.0, SAMPLE_RATE, CHANNELS).unwrap();

        assert_eq!(result.len(), BYTES_PER_SECOND / 2);
        assert_eq!(result, data[48_000..64_000]);
    }
}
