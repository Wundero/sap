//! Signal-to-noise ratio (SNR) estimation for mono audio.

use crate::vad::SpeechSegment;

const MIN_SNR_DB: f64 = -20.0;
const MAX_SNR_DB: f64 = 120.0;

/// Convert signal/noise power ratio to SNR in dB, clamped to `[-20.0, 120.0]`.
///
/// `signal_power == 0.0` yields `-20.0` (log10 of zero is `-inf`).
#[must_use]
fn snr_db(signal_power: f64, noise_power: f64) -> f64 {
    let db = 10.0 * (signal_power / noise_power).log10();
    db.clamp(MIN_SNR_DB, MAX_SNR_DB)
}

/// Estimate SNR in dB from speech segments.
///
/// Samples inside any speech segment contribute to `signal_power`
/// (mean square), samples outside contribute to `noise_power`. Returns
/// [`f64::NEG_INFINITY`] when the audio is empty, contains no speech
/// samples, or contains no non-speech samples.
///
/// # Panics
///
/// Never; segment bounds are clamped to the audio length.
#[must_use]
pub fn estimate_snr(
    audio_samples: &[f32],
    speech_segments: &[SpeechSegment],
    sample_rate: u32,
) -> f64 {
    if audio_samples.is_empty() {
        return f64::NEG_INFINITY;
    }
    let len = audio_samples.len();
    let rate = f64::from(sample_rate);

    // Boolean mask of in-speech sample indices.
    let mut speech_mask = vec![false; len];
    for segment in speech_segments {
        let start_sample = (segment.start * rate) as usize;
        let end_sample = (segment.end * rate) as usize;
        let start = start_sample.min(len);
        let end = end_sample.min(len);
        if start < end {
            speech_mask[start..end].fill(true);
        }
    }

    let mut signal_sum = 0.0_f64;
    let mut signal_count = 0_usize;
    let mut noise_sum = 0.0_f64;
    let mut noise_count = 0_usize;
    for (i, &sample) in audio_samples.iter().enumerate() {
        let square = f64::from(sample) * f64::from(sample);
        if speech_mask[i] {
            signal_sum += square;
            signal_count += 1;
        } else {
            noise_sum += square;
            noise_count += 1;
        }
    }

    if signal_count == 0 || noise_count == 0 {
        return f64::NEG_INFINITY;
    }
    let signal_power = signal_sum / signal_count as f64;
    let noise_power = noise_sum / noise_count as f64;
    snr_db(signal_power, noise_power)
}

/// Energy-based SNR estimate without VAD segments.
///
/// Splits audio into 20 ms frames, sorts frames by energy, and uses the
/// bottom 30% as noise and the top 30% as signal. Returns
/// [`f64::NEG_INFINITY`] for empty audio.
#[must_use]
pub fn estimate_snr_simple(audio: &[f32], sample_rate: u32) -> f64 {
    let frame_size = (f64::from(sample_rate) * 0.020) as usize;
    if frame_size == 0 || audio.is_empty() {
        return f64::NEG_INFINITY;
    }

    let mut energies: Vec<f64> = audio
        .chunks(frame_size)
        .map(|frame| {
            let sum: f64 = frame.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
            sum / frame.len() as f64
        })
        .collect();
    energies.sort_by(f64::total_cmp);

    let noise_frames = (energies.len() * 30 / 100).max(1);
    let noise_power = energies[..noise_frames].iter().sum::<f64>() / noise_frames as f64;
    let signal_power = energies[energies.len() - noise_frames..]
        .iter()
        .sum::<f64>()
        / noise_frames as f64;
    snr_db(signal_power, noise_power)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::{generate_silence, generate_sine_wave};

    const SAMPLE_RATE: u32 = 16_000;

    /// Deterministic pseudo-noise: sum of two inharmonic sines.
    fn noise(amplitude: f32, sample_rate: u32, duration_secs: f32) -> Vec<f32> {
        let n = ((sample_rate as f32) * duration_secs) as usize;
        (0..n)
            .map(|i| {
                let t = i as f32 / sample_rate as f32;
                amplitude
                    * ((2.0 * std::f32::consts::PI * 731.0 * t).sin()
                        + (2.0 * std::f32::consts::PI * 1283.0 * t).sin())
            })
            .collect()
    }

    #[test]
    fn test_snr_clean_signal() {
        let audio = generate_sine_wave(440.0, SAMPLE_RATE, 0.5);
        // Tiny deterministic noise floor appended after the sine.
        let mut audio = [audio, noise(0.001, SAMPLE_RATE, 0.5)].concat();
        let segments = [SpeechSegment {
            start: 0.0,
            end: 0.5,
        }];
        let snr = estimate_snr(&audio, &segments, SAMPLE_RATE);
        assert!(
            snr > 20.0,
            "clean signal SNR should exceed 20 dB, got {snr}"
        );
    }

    #[test]
    fn test_snr_noisy_signal() {
        // Faint sine (signal region) followed by loud noise (noise region).
        let mut audio = generate_sine_wave(440.0, SAMPLE_RATE, 0.5);
        for s in &mut audio {
            *s *= 0.01;
        }
        audio.extend(noise(0.5, SAMPLE_RATE, 0.5));
        let segments = [SpeechSegment {
            start: 0.0,
            end: 0.5,
        }];
        let snr = estimate_snr(&audio, &segments, SAMPLE_RATE);
        assert!(
            snr < 0.0,
            "faint signal over loud noise SNR should be < 0 dB, got {snr}"
        );
    }

    #[test]
    fn test_snr_all_speech() {
        let audio = generate_sine_wave(440.0, SAMPLE_RATE, 0.5);
        let segments = [SpeechSegment {
            start: 0.0,
            end: 0.5,
        }];
        assert_eq!(
            estimate_snr(&audio, &segments, SAMPLE_RATE),
            f64::NEG_INFINITY
        );
    }

    #[test]
    fn test_snr_all_silence() {
        let audio = generate_silence(SAMPLE_RATE, 0.5);
        // No speech segments: no speech samples -> NEG_INFINITY.
        assert_eq!(estimate_snr(&audio, &[], SAMPLE_RATE), f64::NEG_INFINITY);
    }

    #[test]
    fn test_snr_simple_fallback() {
        let mut audio = generate_sine_wave(440.0, SAMPLE_RATE, 0.5);
        audio.extend(noise(0.001, SAMPLE_RATE, 0.5));
        let snr = estimate_snr_simple(&audio, SAMPLE_RATE);
        assert!(snr.is_finite(), "SNR should be finite, got {snr}");
        assert!(
            snr > 0.0,
            "loud-signal/quiet-noise mix should be > 0 dB, got {snr}"
        );
    }

    #[test]
    fn test_snr_db_conversion() {
        let loud = snr_db(1.0, 0.01);
        assert!((loud - 20.0).abs() < 1e-9, "expected 20.0 dB, got {loud}");
        let quiet = snr_db(0.01, 1.0);
        assert!(
            (quiet + 20.0).abs() < 1e-9,
            "expected -20.0 dB, got {quiet}"
        );
        // Clamp floor: zero signal power.
        assert_eq!(snr_db(0.0, 1.0), MIN_SNR_DB);
    }
}
