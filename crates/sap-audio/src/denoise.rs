/// Trait for audio denoising. Object-safe (Send + Sync).
pub trait Denoiser: Send + Sync {
    /// Denoise the input samples and return cleaned samples.
    fn denoise(&self, samples: &[f32]) -> Vec<f32>;
}

/// No-op denoiser that passes samples through unchanged.
pub struct NoopDenoiser;

impl Denoiser for NoopDenoiser {
    fn denoise(&self, samples: &[f32]) -> Vec<f32> {
        samples.to_vec()
    }
}

/// Sherpa-ONNX denoiser (stub for future integration).
pub struct SherpaDenoiser;

impl Denoiser for SherpaDenoiser {
    fn denoise(&self, _samples: &[f32]) -> Vec<f32> {
        unimplemented!("Sherpa-ONNX denoiser not yet implemented")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noop_passthrough() {
        let input = vec![0.1_f32, -0.5, 0.8, 0.0];
        let denoiser = NoopDenoiser;
        let output = denoiser.denoise(&input);
        assert_eq!(output, input);
    }

    #[test]
    fn empty_input() {
        let denoiser = NoopDenoiser;
        let output = denoiser.denoise(&[]);
        assert!(output.is_empty());
    }

    #[test]
    fn trait_object_safety() {
        let denoiser: Box<dyn Denoiser> = Box::new(NoopDenoiser);
        let input = vec![0.1_f32, 0.2, 0.3];
        let output = denoiser.denoise(&input);
        assert_eq!(output, input);
    }
}
