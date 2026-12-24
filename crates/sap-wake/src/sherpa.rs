use std::path::Path;
use std::sync::mpsc;

use sherpa_onnx::{
    KeywordSpotter, KeywordSpotterConfig, OnlineModelConfig, OnlineTransducerModelConfig,
};

use crate::{AcousticWakeBackend, AcousticWakeSession};

/// CPU keyword-spotting backend using a sherpa-onnx streaming transducer model.
pub struct SherpaWakeBackend {
    model_dir: String,
    threshold: f32,
    score: f32,
    threads: i32,
}

impl SherpaWakeBackend {
    /// Creates a backend reading encoder/decoder/joiner/tokens from `model_dir`.
    #[must_use]
    #[tracing::instrument(level = "debug", skip_all)]
    pub fn new(model_dir: impl Into<String>) -> Self {
        Self {
            model_dir: model_dir.into(),
            threshold: 0.25,
            score: 1.0,
            threads: 1,
        }
    }

    /// Sets keyword confidence threshold and boosting score.
    #[must_use]
    pub fn with_tuning(mut self, threshold: f32, score: f32) -> Self {
        self.threshold = threshold;
        self.score = score;
        self
    }

    /// Sets CPU inference threads.
    #[must_use]
    pub fn with_threads(mut self, threads: i32) -> Self {
        self.threads = threads.max(1);
        self
    }

    #[tracing::instrument(level = "debug", skip_all, fields(phrases = phrases.len()))]
    fn spotter(&self, phrases: &[String]) -> Result<KeywordSpotter, String> {
        let root = Path::new(&self.model_dir);
        let config = KeywordSpotterConfig {
            model_config: OnlineModelConfig {
                transducer: OnlineTransducerModelConfig {
                    encoder: Some(root.join("encoder.onnx").to_string_lossy().into_owned()),
                    decoder: Some(root.join("decoder.onnx").to_string_lossy().into_owned()),
                    joiner: Some(root.join("joiner.onnx").to_string_lossy().into_owned()),
                },
                tokens: Some(root.join("tokens.txt").to_string_lossy().into_owned()),
                num_threads: self.threads,
                provider: Some("cpu".into()),
                model_type: Some("zipformer2".into()),
                ..Default::default()
            },
            keywords_buf: Some(phrases.join("\n")),
            keywords_score: self.score,
            keywords_threshold: self.threshold,
            ..Default::default()
        };
        KeywordSpotter::create(&config)
            .ok_or_else(|| format!("failed to create keyword spotter from {}", self.model_dir))
    }
}

impl AcousticWakeBackend for SherpaWakeBackend {
    #[tracing::instrument(level = "debug", skip_all, fields(phrases = phrases.len()))]
    fn start(&self, phrases: &[String]) -> Result<Box<dyn AcousticWakeSession>, String> {
        if phrases.is_empty() {
            return Err("at least one wake phrase is required".into());
        }
        let spotter = self.spotter(phrases)?;
        let (request_tx, request_rx) = mpsc::channel::<Vec<i16>>();
        let (response_tx, response_rx) = mpsc::channel::<Result<Option<String>, String>>();
        std::thread::Builder::new()
            .name("sap-wake-kws".into())
            .spawn(move || {
                let stream = spotter.create_stream();
                while let Ok(pcm) = request_rx.recv() {
                    let samples: Vec<f32> = pcm
                        .iter()
                        .map(|sample| f32::from(*sample) / 32768.0)
                        .collect();
                    stream.accept_waveform(16_000, &samples);
                    let mut matched = None;
                    while spotter.is_ready(&stream) {
                        spotter.decode(&stream);
                        if let Some(result) = spotter.get_result(&stream) {
                            spotter.reset(&stream);
                            matched = Some(result.keyword);
                            break;
                        }
                    }
                    if response_tx.send(Ok(matched)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|error| format!("cannot start wake worker thread: {error}"))?;
        Ok(Box::new(SherpaWakeSession {
            request: request_tx,
            response: response_rx,
        }))
    }
}

struct SherpaWakeSession {
    request: mpsc::Sender<Vec<i16>>,
    response: mpsc::Receiver<Result<Option<String>, String>>,
}

impl AcousticWakeSession for SherpaWakeSession {
    #[tracing::instrument(level = "trace", skip_all, fields(samples = pcm.len()))]
    fn accept(&mut self, pcm: &[i16]) -> Result<Option<String>, String> {
        self.request
            .send(pcm.to_vec())
            .map_err(|_| "wake worker stopped".to_owned())?;
        self.response
            .recv()
            .map_err(|_| "wake worker stopped".to_owned())?
    }
}
