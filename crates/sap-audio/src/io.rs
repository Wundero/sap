use std::path::Path;

/// In-memory audio data representation (mono f32 samples).
#[derive(Debug, Clone)]
pub struct AudioData {
    pub sample_rate: u32,
    pub samples: Vec<f32>,
    pub channels: u16,
}

impl AudioData {
    /// Duration in seconds.
    #[must_use]
    pub fn duration_seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.samples.len() as f64 / f64::from(self.sample_rate)
    }
}

/// Read a WAV file, converting to mono f32 samples.
/// Supports 16-bit PCM and 32-bit float WAV files.
///
/// # Errors
///
/// Returns an error if the file cannot be opened, has an unsupported format, or
/// contains corrupt data.
pub fn read_audio<P: AsRef<Path>>(path: P) -> Result<AudioData, Box<dyn std::error::Error>> {
    let mut reader = hound::WavReader::open(path)?;
    let spec = reader.spec();
    let sample_rate = spec.sample_rate;
    let channels = spec.channels;

    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => {
            let max = i16::MAX as f32;
            reader
                .samples::<i16>()
                .map(|s| s.map(|v| v as f32 / max))
                .collect::<Result<Vec<f32>, _>>()?
        }
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<Vec<f32>, _>>()?,
    };

    // Convert to mono by averaging channels
    let mono = if channels > 1 {
        samples
            .chunks(channels as usize)
            .map(|chunk| chunk.iter().sum::<f32>() / f32::from(channels))
            .collect()
    } else {
        samples
    };

    // Clamp to [-1.0, 1.0]
    let clamped: Vec<f32> = mono.into_iter().map(|s| s.clamp(-1.0, 1.0)).collect();

    Ok(AudioData {
        sample_rate,
        samples: clamped,
        channels: 1,
    })
}

/// Write mono f32 samples as 16-bit PCM WAV file.
///
/// # Errors
///
/// Returns an error if the file cannot be created or samples cannot be written.
pub fn write_wav<P: AsRef<Path>>(
    path: P,
    samples: &[f32],
    sample_rate: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for &s in samples {
        let clamped = s.clamp(-1.0, 1.0);
        writer.write_sample((clamped * i16::MAX as f32) as i16)?;
    }
    writer.finalize()?;
    Ok(())
}

/// Write a segment of audio to a WAV file.
///
/// # Errors
///
/// Returns an error if the segment cannot be written.
pub fn write_segment<P: AsRef<Path>>(
    path: P,
    audio: &AudioData,
    start_sample: usize,
    end_sample: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let end = end_sample.min(audio.samples.len());
    let start = start_sample.min(end);
    write_wav(path, &audio.samples[start..end], audio.sample_rate)
}

/// Generate sine wave samples at given frequency.
#[must_use]
pub fn generate_sine_wave(freq: f32, sample_rate: u32, duration_secs: f32) -> Vec<f32> {
    let n = ((sample_rate as f32) * duration_secs) as usize;
    (0..n)
        .map(|i| {
            let t = i as f32 / sample_rate as f32;
            (2.0 * std::f32::consts::PI * freq * t).sin()
        })
        .collect()
}

/// Generate silence samples (all zeros).
#[must_use]
pub fn generate_silence(sample_rate: u32, duration_secs: f32) -> Vec<f32> {
    let n = ((sample_rate as f32) * duration_secs) as usize;
    vec![0.0_f32; n]
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_RATE: u32 = 16000;
    const TEST_PATH: &str = "/tmp/sap_test_audio.wav";

    #[test]
    fn write_read_roundtrip() {
        let original = generate_sine_wave(440.0, SAMPLE_RATE, 0.5);
        write_wav(TEST_PATH, &original, SAMPLE_RATE).expect("write_wav should succeed");
        let audio = read_audio(TEST_PATH).expect("read_audio should succeed");
        assert_eq!(audio.sample_rate, SAMPLE_RATE);
        assert_eq!(audio.channels, 1);
        assert_eq!(audio.samples.len(), original.len());
        // Compare within tolerance due to i16 quantization
        for (i, (&orig, &read)) in original.iter().zip(audio.samples.iter()).enumerate() {
            let diff = (orig - read).abs();
            assert!(
                diff < 0.001,
                "sample {i}: original={orig}, read={read}, diff={diff}"
            );
        }
        // Clean up
        let _ = std::fs::remove_file(TEST_PATH);
    }

    #[test]
    fn generate_silence_length() {
        let silence = generate_silence(SAMPLE_RATE, 1.0);
        assert_eq!(silence.len(), 16000);
        assert!(silence.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn generate_sine_wave_length() {
        let sine = generate_sine_wave(440.0, SAMPLE_RATE, 0.5);
        assert_eq!(sine.len(), 8000);
    }

    #[test]
    fn audio_data_duration_seconds() {
        let data = AudioData {
            sample_rate: 16000,
            samples: vec![0.0_f32; 8000],
            channels: 1,
        };
        assert!((data.duration_seconds() - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn audio_data_zero_rate_returns_zero_duration() {
        let data = AudioData {
            sample_rate: 0,
            samples: vec![0.0_f32; 100],
            channels: 1,
        };
        assert_eq!(data.duration_seconds(), 0.0);
    }
}
