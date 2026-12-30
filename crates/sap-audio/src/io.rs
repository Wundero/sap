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
#[tracing::instrument(level = "debug", skip_all, fields(path = %path.as_ref().display()))]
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

/// Deinterleaved planar channel samples: one `Vec<f32>` of time-ordered
/// samples per channel.
pub type PlanarChannels = Vec<Vec<f32>>;

/// Read a WAV file into per-channel planar `f32` samples without downmixing.
///
/// Hound yields samples in interleaved (frame-major) order: for a stereo file
/// the samples alternate `[L0, R0, L1, R1, ...]`. This function deinterleaves
/// that stream so `result[i]` holds channel `i`'s samples in time order. The
/// channel count is `result.len()`, and the sample rate is returned alongside
/// it. Callers that only need the channel count may use `result.len()`.
///
/// Supports 16-bit PCM and 32-bit float WAV files.
///
/// # Errors
///
/// Returns an error if the file cannot be opened, has an unsupported format,
/// declares zero channels, or contains corrupt data.
#[tracing::instrument(level = "debug", skip_all, fields(path = %path.as_ref().display()))]
pub fn read_channels<P: AsRef<Path>>(
    path: P,
) -> Result<(u32, PlanarChannels), Box<dyn std::error::Error>> {
    let mut reader = hound::WavReader::open(path)?;
    let spec = reader.spec();
    let sample_rate = spec.sample_rate;
    let channels = usize::from(spec.channels);
    if channels == 0 {
        return Err("WAV file declares zero channels".into());
    }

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

    let mut planar: Vec<Vec<f32>> = (0..channels)
        .map(|_| Vec::with_capacity(samples.len() / channels))
        .collect();
    for (i, sample) in samples.into_iter().enumerate() {
        planar[i % channels].push(sample);
    }

    Ok((sample_rate, planar))
}

/// Write mono f32 samples as 16-bit PCM WAV file.
///
/// # Errors
///
/// Returns an error if the file cannot be created or samples cannot be written.
#[tracing::instrument(level = "debug", skip_all, fields(path = %path.as_ref().display(), samples = samples.len(), sample_rate))]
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

/// Write interleaved f32 samples as a multi-channel 16-bit PCM WAV file.
///
/// `interleaved` must already be interleaved frame-major (frame 0 channel 0,
/// frame 0 channel 1, …, frame 1 channel 0, …). A zero `channels` is rejected.
///
/// # Errors
///
/// Returns an error if `channels` is zero, the sample count is not a multiple
/// of `channels`, or the file cannot be created or written.
#[tracing::instrument(level = "debug", skip_all, fields(path = %path.as_ref().display(), samples = interleaved.len(), channels, sample_rate))]
pub fn write_wav_multichannel<P: AsRef<Path>>(
    path: P,
    interleaved: &[f32],
    channels: u16,
    sample_rate: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    if channels == 0 {
        return Err("channels must be non-zero".into());
    }
    if !interleaved.len().is_multiple_of(usize::from(channels)) {
        return Err(format!(
            "interleaved sample count {} is not a multiple of {channels} channels",
            interleaved.len()
        )
        .into());
    }
    let spec = hound::WavSpec {
        channels,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for &s in interleaved {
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

/// Near-silence threshold for Whisper edge trimming, in dBFS.
pub const NEAR_SILENCE_DB: f32 = -60.0;
/// Default margin kept around detected speech by [`trim_near_silent_edges`].
pub const EDGE_KEEP_MS: u64 = 500;

/// Trimmed audio together with the original timeline offsets.
#[derive(Debug, Clone, PartialEq)]
pub struct TrimmedAudio {
    /// Trimmed mono samples.
    pub samples: Vec<f32>,
    /// First retained sample index in the original input.
    pub start_sample: u64,
    /// Total sample count before trimming.
    pub original_samples: u64,
    /// Sample rate of the input.
    pub sample_rate: u32,
}

impl TrimmedAudio {
    /// Whether trimming removed all audio (all-silent input).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Start offset of the trimmed samples in milliseconds.
    #[must_use]
    pub fn start_ms(&self) -> u64 {
        if self.sample_rate == 0 {
            return 0;
        }
        self.start_sample.saturating_mul(1000) / u64::from(self.sample_rate)
    }

    /// Start offset of the trimmed samples in seconds.
    #[must_use]
    pub fn start_seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.start_sample as f64 / f64::from(self.sample_rate)
    }

    /// Original input duration in milliseconds.
    #[must_use]
    pub fn original_duration_ms(&self) -> u64 {
        if self.sample_rate == 0 {
            return 0;
        }
        self.original_samples.saturating_mul(1000) / u64::from(self.sample_rate)
    }

    /// Original input duration in seconds.
    #[must_use]
    pub fn original_duration_seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.original_samples as f64 / f64::from(self.sample_rate)
    }
}

/// Trims near-silent leading and trailing edges and reports the original timeline offset.
///
/// Frames are 20 ms RMS windows; frames below `-60 dBFS` are near-silent. An
/// all-silent input returns empty samples with its original sample count so
/// callers can skip decoding consistently.
#[must_use]
pub fn trim_near_silent_edges_with_offset(
    samples: &[f32],
    sample_rate: u32,
    keep_ms: u64,
) -> TrimmedAudio {
    let original_samples = samples.len() as u64;
    if samples.is_empty() || sample_rate == 0 {
        return TrimmedAudio {
            samples: Vec::new(),
            start_sample: 0,
            original_samples,
            sample_rate,
        };
    }
    let frame_len = (sample_rate as usize / 50).max(1);
    let threshold = 10_f32.powf(NEAR_SILENCE_DB / 20.0);
    let frames: Vec<&[f32]> = samples.chunks(frame_len).collect();
    let is_voiced = |frame: &[f32]| -> bool {
        if frame.is_empty() {
            return false;
        }
        let mean_square =
            frame.iter().map(|sample| sample * sample).sum::<f32>() / frame.len() as f32;
        mean_square.sqrt() >= threshold
    };
    let Some(first) = frames.iter().position(|frame| is_voiced(frame)) else {
        return TrimmedAudio {
            samples: Vec::new(),
            start_sample: 0,
            original_samples,
            sample_rate,
        };
    };
    let last = frames
        .iter()
        .rposition(|frame| is_voiced(frame))
        .unwrap_or(first);
    let keep_samples = usize::try_from(u64::from(sample_rate).saturating_mul(keep_ms) / 1000)
        .unwrap_or(usize::MAX);
    let start = first.saturating_mul(frame_len).saturating_sub(keep_samples);
    let end = ((last + 1).saturating_mul(frame_len))
        .saturating_add(keep_samples)
        .min(samples.len());
    TrimmedAudio {
        samples: samples[start..end].to_vec(),
        start_sample: start as u64,
        original_samples,
        sample_rate,
    }
}

/// Trims near-silent leading and trailing edges, keeping `keep_ms` around speech.
///
/// Frames are 20 ms RMS windows; frames below `-60 dBFS` are near-silent. An
/// all-silent input returns an empty slice so Whisper does not decode silence.
#[must_use]
pub fn trim_near_silent_edges(samples: &[f32], sample_rate: u32, keep_ms: u64) -> Vec<f32> {
    trim_near_silent_edges_with_offset(samples, sample_rate, keep_ms).samples
}

/// Resample mono audio via linear interpolation.
///
/// Returns `samples.to_vec()` when `from_rate == to_rate`, and an empty vector
/// when `samples` is empty or either rate is zero. Output length is
/// `round(len * to_rate / from_rate)`.
#[must_use]
#[tracing::instrument(level = "trace", skip_all, fields(samples = samples.len(), from_rate, to_rate))]
pub fn resample(samples: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if samples.is_empty() || from_rate == 0 || to_rate == 0 {
        return Vec::new();
    }
    if from_rate == to_rate {
        return samples.to_vec();
    }

    let ratio = f64::from(from_rate) / f64::from(to_rate);
    let out_len = (samples.len() as f64 / ratio).round() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src = i as f64 * ratio;
        let idx0 = src.floor() as usize;
        let idx1 = (idx0 + 1).min(samples.len() - 1);
        let frac = (src - idx0 as f64) as f32;
        out.push(samples[idx0] * (1.0 - frac) + samples[idx1] * frac);
    }
    out
}

/// Generate an amplitude-modulated multi-harmonic signal that `earshot` reliably
/// scores as speech, normalized to [-1, 1].
#[must_use]
pub fn generate_speech_like(sample_rate: u32, duration_secs: f32) -> Vec<f32> {
    let n = ((sample_rate as f32) * duration_secs) as usize;
    (0..n)
        .map(|i| {
            let t = i as f32 / sample_rate as f32;
            let env = 0.5 + 0.5 * (2.0 * std::f32::consts::PI * 4.0 * t).sin();
            let f0 = 120.0 + 30.0 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
            let sig = 0.7 * (2.0 * std::f32::consts::PI * f0 * t).sin()
                + 0.3 * (2.0 * std::f32::consts::PI * 2.0 * f0 * t).sin()
                + 0.2 * (2.0 * std::f32::consts::PI * 3.0 * f0 * t).sin();
            (sig * env * 0.6).clamp(-1.0, 1.0)
        })
        .collect()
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

    #[test]
    fn resample_same_rate_is_identity() {
        let samples = generate_sine_wave(440.0, SAMPLE_RATE, 0.5);
        let out = resample(&samples, SAMPLE_RATE, SAMPLE_RATE);
        assert_eq!(out, samples);
    }

    #[test]
    fn resample_44100_to_16000_has_expected_length_and_range() {
        let samples = generate_sine_wave(440.0, 44_100, 1.0);
        let out = resample(&samples, 44_100, 16_000);
        let expected_len = (samples.len() as f64 * 16_000.0 / 44_100.0).round() as usize;
        assert_eq!(out.len(), expected_len);
        assert!(
            out.iter().all(|&s| s.abs() <= 1.0),
            "resampled values must stay in [-1, 1]"
        );
    }

    #[test]
    fn resample_zero_rate_returns_empty() {
        let samples = generate_sine_wave(440.0, SAMPLE_RATE, 0.1);
        assert!(resample(&samples, 0, 16_000).is_empty());
        assert!(resample(&samples, 16_000, 0).is_empty());
        assert!(resample(&[], 16_000, 44_100).is_empty());
    }

    #[test]
    fn read_channels_deinterleaves_stereo() {
        let path = "/tmp/sap_test_stereo.wav";
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        {
            let mut writer = hound::WavWriter::create(path, spec).expect("create stereo wav");
            for i in 0..100 {
                writer.write_sample((i * 100) as i16).expect("left sample");
                writer.write_sample((i * 200) as i16).expect("right sample");
            }
            writer.finalize().expect("finalize stereo wav");
        }

        let (rate, planar) = read_channels(path).expect("read_channels");
        assert_eq!(rate, SAMPLE_RATE);
        assert_eq!(planar.len(), 2, "two channels");
        assert_eq!(planar[0].len(), 100, "100 frames per channel");
        assert_eq!(planar[1].len(), 100);

        let max = i16::MAX as f32;
        assert!(
            (planar[0][1] - (100.0 / max)).abs() < 1e-4,
            "left channel value"
        );
        assert!(
            (planar[1][1] - (200.0 / max)).abs() < 1e-4,
            "right channel value"
        );

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn read_channels_mono_is_single_channel() {
        let original = generate_sine_wave(440.0, SAMPLE_RATE, 0.1);
        write_wav(TEST_PATH, &original, SAMPLE_RATE).expect("write mono wav");
        let (rate, planar) = read_channels(TEST_PATH).expect("read_channels");
        assert_eq!(rate, SAMPLE_RATE);
        assert_eq!(planar.len(), 1, "mono wav yields one channel");
        assert_eq!(planar[0].len(), original.len());
        let _ = std::fs::remove_file(TEST_PATH);
    }

    #[test]
    fn trim_near_silent_edges_keeps_half_second_around_speech_and_reports_offset() {
        let rate = SAMPLE_RATE;
        let mut samples = vec![0.0_f32; rate as usize * 2];
        samples.extend(generate_sine_wave(440.0, rate, 1.0));
        samples.extend(vec![0.0_f32; rate as usize * 2]);
        let trimmed = trim_near_silent_edges_with_offset(&samples, rate, 500);
        let expected = rate as usize * 2;
        assert!(
            trimmed.samples.len().abs_diff(expected) <= rate as usize / 25,
            "trimmed len {} expected about {expected}",
            trimmed.samples.len()
        );
        assert!(trimmed.samples.iter().any(|sample| sample.abs() > 0.1));
        assert!(trimmed.samples[0].abs() < 0.01);
        assert!(trimmed.samples[trimmed.samples.len() - 1].abs() < 0.01);
        assert!(trimmed.start_ms() >= 1_400 && trimmed.start_ms() <= 1_600);
        assert_eq!(trimmed.original_duration_ms(), 5_000);
        assert_eq!(trim_near_silent_edges(&samples, rate, 500), trimmed.samples);
    }

    #[test]
    fn trim_near_silent_edges_leading_silence_over_half_second_keeps_timeline_offset() {
        let rate = SAMPLE_RATE;
        let mut samples = vec![0.0_f32; rate as usize * 2];
        samples.extend(generate_sine_wave(440.0, rate, 0.5));
        let trimmed = trim_near_silent_edges_with_offset(&samples, rate, 500);
        assert!(trimmed.start_ms() > 500, "{}", trimmed.start_ms());
        assert_eq!(trimmed.original_duration_ms(), 2_500);
        assert_eq!(trimmed.samples.len(), rate as usize);
    }

    #[test]
    fn trim_near_silent_edges_trims_very_quiet_edges_and_keeps_speech() {
        let rate = SAMPLE_RATE;
        let mut samples = vec![0.0005_f32; rate as usize];
        let speech = generate_sine_wave(300.0, rate, 0.4);
        let start = samples.len();
        samples.extend(&speech);
        let speech_end = samples.len();
        samples.extend(vec![0.0005_f32; rate as usize]);
        let trimmed = trim_near_silent_edges(&samples, rate, 500);
        assert!(trimmed.iter().any(|sample| sample.abs() > 0.1));
        assert!(
            trimmed.len() < samples.len(),
            "quiet edges should be trimmed"
        );
        let _ = (start, speech_end);
    }

    #[test]
    fn trim_near_silent_edges_all_silence_is_empty_with_original_duration() {
        assert!(trim_near_silent_edges(&[], SAMPLE_RATE, 500).is_empty());
        assert!(
            trim_near_silent_edges(&vec![0.0; SAMPLE_RATE as usize], SAMPLE_RATE, 500).is_empty()
        );
        assert!(
            trim_near_silent_edges(&vec![0.0001_f32; SAMPLE_RATE as usize], SAMPLE_RATE, 500)
                .is_empty()
        );
        let silent =
            trim_near_silent_edges_with_offset(&vec![0.0; SAMPLE_RATE as usize], SAMPLE_RATE, 500);
        assert!(silent.is_empty());
        assert_eq!(silent.start_ms(), 0);
        assert_eq!(silent.original_duration_ms(), 1_000);
    }

    #[test]
    fn generate_speech_like_nonempty_and_bounded() {
        let samples = generate_speech_like(SAMPLE_RATE, 0.5);
        assert_eq!(samples.len(), 8000);
        assert!(
            samples.iter().all(|&s| s.abs() <= 1.0),
            "all samples must be within [-1, 1]"
        );
        assert!(
            samples.iter().any(|&s| s.abs() > 0.01),
            "speech-like signal must be non-silent"
        );
    }
}
