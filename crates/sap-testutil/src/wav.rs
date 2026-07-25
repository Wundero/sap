use hound::{WavSpec, WavWriter};
use std::io::Cursor;

/// Generate a silent WAV file (16kHz, mono, 16-bit PCM).
pub fn generate_silence_wav(duration_secs: f32) -> Vec<u8> {
    let sample_rate: u32 = 16000;
    let num_samples = (sample_rate as f32 * duration_secs) as usize;
    let mut buf = Cursor::new(Vec::new());
    let spec = WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = WavWriter::new(&mut buf, spec).unwrap();
    for _ in 0..num_samples {
        writer.write_sample(0i16).unwrap();
    }
    writer.finalize().unwrap();
    buf.into_inner()
}

/// Generate a sine wave WAV file at the given frequency (16kHz, mono).
pub fn generate_tone_wav(freq: f32, duration_secs: f32) -> Vec<u8> {
    let sample_rate: u32 = 16000;
    let num_samples = (sample_rate as f32 * duration_secs) as usize;
    let max_amp = i16::MAX as f32;
    let mut buf = Cursor::new(Vec::new());
    let spec = WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = WavWriter::new(&mut buf, spec).unwrap();
    for i in 0..num_samples {
        let t = i as f32 / sample_rate as f32;
        let sample = (2.0 * std::f32::consts::PI * freq * t).sin() * max_amp;
        writer.write_sample(sample as i16).unwrap();
    }
    writer.finalize().unwrap();
    buf.into_inner()
}

/// Generate a speech-like WAV: alternating noise bursts and silence gaps.
/// Pattern: 0.3s noise (mixed 200Hz+400Hz tones), 0.2s silence, repeating.
pub fn generate_speech_like_wav(duration_secs: f32) -> Vec<u8> {
    let sample_rate: u32 = 16000;
    let num_samples = (sample_rate as f32 * duration_secs) as usize;
    let max_amp = i16::MAX as f32;
    let burst_duration = (sample_rate as f32 * 0.3) as usize;
    let gap_duration = (sample_rate as f32 * 0.2) as usize;
    let cycle = burst_duration + gap_duration;
    let noise_amp = max_amp * 0.5;

    let mut buf = Cursor::new(Vec::new());
    let spec = WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = WavWriter::new(&mut buf, spec).unwrap();
    for i in 0..num_samples {
        let pos_in_cycle = i % cycle;
        let sample = if pos_in_cycle < burst_duration {
            let t = i as f32 / sample_rate as f32;
            ((2.0 * std::f32::consts::PI * 200.0 * t).sin()
                + (2.0 * std::f32::consts::PI * 400.0 * t).sin())
                * 0.5
                * noise_amp
        } else {
            0.0
        };
        writer.write_sample(sample as i16).unwrap();
    }
    writer.finalize().unwrap();
    buf.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_wav_is_valid() {
        let wav_bytes = generate_silence_wav(1.0);
        let mut reader = hound::WavReader::new(std::io::Cursor::new(&wav_bytes)).unwrap();
        assert_eq!(reader.spec().sample_rate, 16000);
        assert_eq!(reader.spec().channels, 1);
        let samples: Vec<i16> = reader.samples::<i16>().map(|s| s.unwrap()).collect();
        assert!(!samples.is_empty());
        // All samples should be zero (or very close)
        assert!(samples.iter().all(|&s| s == 0));
    }

    #[test]
    fn tone_wav_is_valid() {
        let wav_bytes = generate_tone_wav(440.0, 0.5);
        let mut reader = hound::WavReader::new(std::io::Cursor::new(&wav_bytes)).unwrap();
        let samples: Vec<i16> = reader.samples::<i16>().map(|s| s.unwrap()).collect();
        assert!(samples.len() > 1000);
        // At least some non-zero samples
        assert!(samples.iter().any(|&s| s != 0));
    }

    #[test]
    fn speech_like_wav_has_both_regions() {
        let wav_bytes = generate_speech_like_wav(2.0);
        let mut reader = hound::WavReader::new(std::io::Cursor::new(&wav_bytes)).unwrap();
        let samples: Vec<i16> = reader.samples::<i16>().map(|s| s.unwrap()).collect();
        let has_nonzero = samples.iter().any(|&s| s != 0);
        let has_zero = samples.iter().any(|&s| s == 0);
        assert!(has_nonzero, "should have non-zero (burst) regions");
        assert!(has_zero, "should have zero (silence) regions");
    }
}
