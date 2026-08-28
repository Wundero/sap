//! Speaker embedding extraction.
//!
//! Provides a trait for extracting fixed-dimension speaker embeddings from
//! audio, plus a sherpa-onnx 3D-Speaker implementation and a deterministic
//! mock for tests. All full-labeling tiers share this extractor.

use std::io::Cursor;

use async_trait::async_trait;

/// Extract a fixed-dimension speaker embedding from mono `f32` audio samples.
#[async_trait]
pub trait EmbeddingExtractor: Send + Sync {
    /// Run the extractor over the given samples at `sample_rate`.
    ///
    /// # Errors
    ///
    /// Returns an error when the model is unavailable or extraction fails.
    async fn extract(&self, samples: &[f32], sample_rate: u32) -> anyhow::Result<Vec<f32>>;
}

/// Decode WAV bytes into mono `f32` samples and the sample rate.
///
/// # Errors
///
/// Returns an error when the bytes are not a valid WAV stream in a supported
/// format (16-bit PCM or 32-bit float).
pub fn decode_wav_bytes(bytes: &[u8]) -> anyhow::Result<(Vec<f32>, u32)> {
    let mut reader = hound::WavReader::new(Cursor::new(bytes))
        .map_err(|e| anyhow::anyhow!("invalid wav: {e}"))?;
    let spec = reader.spec();
    let sample_rate = spec.sample_rate;
    let channels = spec.channels;

    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => {
            let max = f32::from(i16::MAX);
            reader
                .samples::<i16>()
                .map(|s| s.map(|v| f32::from(v) / max))
                .collect::<Result<Vec<f32>, _>>()
                .map_err(|e| anyhow::anyhow!("wav sample decode error: {e}"))?
        }
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<Vec<f32>, _>>()
            .map_err(|e| anyhow::anyhow!("wav sample decode error: {e}"))?,
    };

    let mono = if channels > 1 {
        samples
            .chunks(usize::from(channels))
            .map(|chunk| chunk.iter().sum::<f32>() / f32::from(channels))
            .collect()
    } else {
        samples
    };

    Ok((mono, sample_rate))
}

/// sherpa-onnx 3D-Speaker embedding extractor.
///
/// Available only with the `sherpa` cargo feature (which links the native
/// `sherpa-onnx-c-api` + `onnxruntime` libraries). The underlying
/// `sherpa_onnx::SpeakerEmbeddingExtractor` is created per call because it is
/// not safe to reuse across concurrent tasks.
#[cfg(feature = "sherpa")]
pub struct SherpaEmbeddingExtractor {
    model_path: String,
}

#[cfg(feature = "sherpa")]
impl SherpaEmbeddingExtractor {
    /// Build an extractor that loads the model at `model_path` per extraction.
    #[must_use]
    pub fn new(model_path: String) -> Self {
        Self { model_path }
    }
}

#[cfg(feature = "sherpa")]
#[async_trait]
impl EmbeddingExtractor for SherpaEmbeddingExtractor {
    async fn extract(&self, samples: &[f32], sample_rate: u32) -> anyhow::Result<Vec<f32>> {
        let model_path = self.model_path.clone();
        let owned = samples.to_vec();
        tokio::task::spawn_blocking(move || extract_blocking(&model_path, &owned, sample_rate))
            .await
            .map_err(|e| anyhow::anyhow!("embedding task join failed: {e}"))?
    }
}

#[cfg(feature = "sherpa")]
fn extract_blocking(
    model_path: &str,
    samples: &[f32],
    sample_rate: u32,
) -> anyhow::Result<Vec<f32>> {
    let config = sherpa_onnx::SpeakerEmbeddingExtractorConfig {
        model: Some(model_path.to_string()),
        ..Default::default()
    };
    let extractor = sherpa_onnx::SpeakerEmbeddingExtractor::create(&config)
        .ok_or_else(|| anyhow::anyhow!("failed to create speaker embedding extractor"))?;

    let stream = extractor
        .create_stream()
        .ok_or_else(|| anyhow::anyhow!("failed to create embedding stream"))?;
    stream.accept_waveform(sample_rate as i32, samples);
    stream.input_finished();

    if !extractor.is_ready(&stream) {
        return Err(anyhow::anyhow!("embedding stream not ready"));
    }
    extractor
        .compute(&stream)
        .ok_or_else(|| anyhow::anyhow!("embedding computation failed"))
}

/// Extractor that always fails — used when the `sherpa` feature is disabled,
/// so full-labeling tiers surface a clear error instead of silently producing
/// wrong results.
#[derive(Debug, Clone, Default)]
pub struct FailingEmbeddingExtractor;

#[async_trait]
impl EmbeddingExtractor for FailingEmbeddingExtractor {
    async fn extract(&self, _samples: &[f32], _sample_rate: u32) -> anyhow::Result<Vec<f32>> {
        Err(anyhow::anyhow!(
            "sherpa feature disabled; embedding extraction unavailable"
        ))
    }
}

/// Deterministic mock extractor for tests.
///
/// Derives an embedding from the audio content by averaging energy over
/// `EMBEDDING_DIM` equal-width chunks, so distinct audio yields distinct
/// embeddings and identical audio yields identical embeddings.
#[derive(Debug, Clone, Default)]
pub struct MockEmbeddingExtractor;

/// Dimension of the mock embedding. Matches the `vector(192)` column width in
/// `speaker_samples` via [`sap_core::enrollment::SPEAKER_EMBEDDING_DIM`].
pub const MOCK_EMBEDDING_DIM: usize = sap_core::enrollment::SPEAKER_EMBEDDING_DIM;

#[async_trait]
impl EmbeddingExtractor for MockEmbeddingExtractor {
    async fn extract(&self, samples: &[f32], _sample_rate: u32) -> anyhow::Result<Vec<f32>> {
        Ok(mock_embedding(samples))
    }
}

/// Content-derived deterministic embedding used by [`MockEmbeddingExtractor`].
#[must_use]
pub fn mock_embedding(samples: &[f32]) -> Vec<f32> {
    let dim = MOCK_EMBEDDING_DIM;
    let mut out = vec![0.0_f32; dim];
    if samples.is_empty() {
        return out;
    }
    let chunk = samples.len().div_ceil(dim);
    for (i, sample) in samples.iter().enumerate() {
        out[i / chunk] += sample * sample;
    }
    for v in &mut out {
        *v = (*v / chunk as f32).sqrt();
    }
    let norm = out.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 0.0 {
        for v in &mut out {
            *v /= norm;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_wav_roundtrip() {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut buf = Cursor::new(Vec::new());
        {
            let mut writer = hound::WavWriter::new(&mut buf, spec).unwrap();
            for i in 0..1600 {
                writer
                    .write_sample(((i % 100) as f32 / 100.0 * f32::from(i16::MAX)) as i16)
                    .unwrap();
            }
            writer.finalize().unwrap();
        }
        let (samples, rate) = decode_wav_bytes(buf.get_ref()).unwrap();
        assert_eq!(rate, 16_000);
        assert_eq!(samples.len(), 1600);
    }

    #[test]
    fn decode_wav_rejects_non_audio() {
        assert!(decode_wav_bytes(b"not a wav").is_err());
    }

    #[test]
    fn mock_embedding_is_deterministic_and_content_sensitive() {
        let a = sap_audio::io::generate_speech_like(16_000, 0.1);
        let b = sap_audio::io::generate_sine_wave(440.0, 16_000, 0.1);
        let ea = mock_embedding(&a);
        let eb = mock_embedding(&b);
        assert_eq!(ea, mock_embedding(&a));
        assert_eq!(ea.len(), MOCK_EMBEDDING_DIM);
        assert_ne!(ea, eb);
    }
}
