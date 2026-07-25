//! WAV decoding utilities.

use std::io::Cursor;

/// Decode a WAV file from raw bytes into normalized f32 samples and sample rate.
///
/// # Errors
///
/// Returns an error if the bytes are not a valid WAV file or contain an
/// unsupported sample format.
pub fn decode_wav(bytes: &[u8]) -> Result<(Vec<f32>, i32), String> {
    let cursor = Cursor::new(bytes.to_vec());
    let mut reader =
        hound::WavReader::new(cursor).map_err(|err| format!("invalid wav: {err}"))?;
    let spec = reader.spec();
    let sample_rate = i32::try_from(spec.sample_rate)
        .map_err(|_| format!("unsupported sample rate: {}", spec.sample_rate))?;

    let max = f32::from(i16::MAX);
    let samples: Result<Vec<f32>, _> = reader
        .samples::<i16>()
        .map(|sample| sample.map(|value| f32::from(value) / max))
        .collect();

    let samples = samples.map_err(|err| format!("wav sample decode error: {err}"))?;
    Ok((samples, sample_rate))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn synthetic_wav_bytes() -> Vec<u8> {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut buffer = Vec::new();
        {
            let mut writer =
                hound::WavWriter::new(Cursor::new(&mut buffer), spec).expect("wav writer");
            for index in 0..16000 {
                let t = index as f32 / 16000.0;
                let sample = (2.0 * std::f32::consts::PI * 440.0 * t).sin();
                writer
                    .write_sample((sample * f32::from(i16::MAX)) as i16)
                    .expect("write sample");
            }
            writer.finalize().expect("finalize wav");
        }
        buffer
    }

    #[test]
    fn decode_wav_parses_synthetic_mono_i16() {
        let bytes = synthetic_wav_bytes();
        let (samples, rate) = decode_wav(&bytes).expect("decode wav");
        assert_eq!(rate, 16000);
        assert_eq!(samples.len(), 16000);
    }
}
