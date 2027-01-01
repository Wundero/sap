//! In-process Candle inference backend behind the shared SAP model-stage contracts.
//!
//! The first implementation is Whisper ASR. Qwen3-ASR's audio encoder is not yet
//! implemented in Candle; see `docs/candle-inference.md` for the port assessment.

mod whisper;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sap_domain::Transcript;
use sap_processing::{
    AsrStage, AudioInput, BackendFactory, BackendOptions, BackendRegistry, BoundAsr,
    FaultIsolatedTranscriber, ModelBinding, ModelError, StageKind, TranscribeError,
    TranscribePolicy, Transcriber, decode_pcm16k, prepare_model_assets,
};
use whisper::WhisperEngine;

const DEFAULT_QUEUE_TIMEOUT: Duration = Duration::from_secs(30);

/// Factory for the in-process `native` backend implemented with Candle.
#[derive(Debug, Clone)]
pub struct CandleBackendFactory {
    max_concurrency: usize,
    queue_timeout: Duration,
}

impl Default for CandleBackendFactory {
    fn default() -> Self {
        Self::new()
    }
}

impl CandleBackendFactory {
    /// Creates a factory with one in-flight inference permit and a 30 second queue timeout.
    #[must_use]
    pub fn new() -> Self {
        Self {
            max_concurrency: 1,
            queue_timeout: DEFAULT_QUEUE_TIMEOUT,
        }
    }

    /// Sets the in-flight inference limit and how long a request may wait for a permit.
    #[must_use]
    pub fn with_limits(mut self, max_concurrency: usize, queue_timeout: Duration) -> Self {
        self.max_concurrency = max_concurrency.max(1);
        self.queue_timeout = queue_timeout;
        self
    }

    fn unavailable(
        binding: &ModelBinding,
        stage: StageKind,
        message: impl Into<String>,
    ) -> ModelError {
        ModelError::BackendUnavailable {
            backend: binding.backend,
            stage,
            id: binding.id.clone(),
            message: message.into(),
        }
    }
}

#[async_trait]
impl BackendFactory for CandleBackendFactory {
    fn kind(&self) -> sap_processing::BackendKind {
        sap_processing::BackendKind::Native
    }

    fn validate_stage(
        &self,
        binding: &ModelBinding,
        stage: StageKind,
        _url: Option<&str>,
    ) -> Result<(), ModelError> {
        if stage != StageKind::Asr {
            return Err(Self::unavailable(
                binding,
                stage,
                "the Candle native backend currently implements only the asr stage",
            ));
        }
        match binding.architecture.as_deref() {
            Some("whisper") => Ok(()),
            Some(other) => Err(Self::unavailable(
                binding,
                stage,
                format!(
                    "the Candle native backend does not implement architecture '{other}'; currently supported: whisper (see docs/candle-inference.md for Qwen3-ASR port cost)"
                ),
            )),
            None => Err(Self::unavailable(
                binding,
                stage,
                "native models must declare architecture = \"whisper\" in their manifest",
            )),
        }
    }

    async fn build_asr(
        &self,
        binding: ModelBinding,
        options: &BackendOptions,
    ) -> Result<Box<dyn AsrStage>, ModelError> {
        self.validate_stage(&binding, StageKind::Asr, options.base_url.as_deref())?;
        let Some(weights_path) = options.weights_path.as_deref() else {
            return Err(Self::unavailable(
                &binding,
                StageKind::Asr,
                "native backend requires a verified cached weights path; ensure pipeline weights are prepared before building",
            ));
        };
        let assets = prepare_model_assets(weights_path)
            .map_err(|message| Self::unavailable(&binding, StageKind::Asr, message))?;
        let engine = WhisperEngine::load(&assets)
            .map_err(|message| Self::unavailable(&binding, StageKind::Asr, message))?;
        let inner: Box<dyn Transcriber> = Box::new(CandleWhisperTranscriber {
            engine: Arc::new(engine),
        });
        let isolated =
            FaultIsolatedTranscriber::new(inner, self.max_concurrency, self.queue_timeout);
        Ok(Box::new(BoundAsr::new(binding, Box::new(isolated))))
    }
}

/// Registers the Candle native factory with a backend registry.
pub fn register(backends: &mut BackendRegistry) {
    backends.register(Arc::new(CandleBackendFactory::new()));
}

fn expected_languages_for_policy(policy: &TranscribePolicy) -> Option<Vec<String>> {
    policy
        .effective_expected_languages()
        .map(sap_processing::canonical_language_list)
}

struct CandleWhisperTranscriber {
    engine: Arc<WhisperEngine>,
}

fn finalize_transcript(output: whisper::WhisperOutput, policy: &TranscribePolicy) -> Transcript {
    let mut transcript = output.into_transcript();
    sap_processing::append_keyterm_and_prompt_ignored_warnings(
        &mut transcript,
        "candle whisper",
        policy,
    );
    transcript
}

#[async_trait]
impl Transcriber for CandleWhisperTranscriber {
    #[tracing::instrument(skip_all, level = "debug", fields(bytes = audio.bytes.len(), language = ?policy.language))]
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        let pcm = decode_pcm16k(audio.bytes, audio.media_type).await?;
        let audio_seconds = Some(pcm.len() as f64 / 16_000.0);
        let samples: Vec<f32> = pcm
            .into_iter()
            .map(|sample| f32::from(sample) / 32768.0)
            .collect();
        let engine = self.engine.clone();
        let language = policy.language.clone();
        let expected_languages = expected_languages_for_policy(policy);
        let join = tokio::task::spawn_blocking(move || {
            sap_telemetry::usage::measure_in_process(
                "transcribe",
                "whisper-candle",
                None,
                audio_seconds,
                false,
                sap_telemetry::BatchBasis::AudioSeconds,
                || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        engine.transcribe_pcm(
                            &samples,
                            language.as_deref(),
                            expected_languages.as_deref(),
                        )
                    }));
                    match result {
                        Ok(Ok(output)) => Ok(output),
                        Ok(Err(message)) => Err(format!("candle whisper failed: {message}")),
                        Err(_) => Err("candle whisper panicked during inference".to_owned()),
                    }
                },
            )
            .map(|(output, _report)| output)
        });
        match join.await {
            Ok(Ok(output)) => Ok(finalize_transcript(output, policy)),
            Ok(Err(message)) => Err(TranscribeError::new(message)),
            Err(error) => Err(TranscribeError::new(format!(
                "candle whisper task failed: {error}"
            ))),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use sap_processing::{BackendKind, CompliancePolicy, ModelManifest, ModelRegistry};

    fn binding(architecture: Option<&str>, backend: &str, stages: &[&str]) -> ModelBinding {
        let architecture = architecture
            .map(|value| format!("architecture = \"{value}\"\n"))
            .unwrap_or_default();
        let stages = stages
            .iter()
            .map(|stage| format!("\"{stage}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let manifest = ModelManifest::parse(&format!(
            r#"
schema = 1
id = "whisper-test"
version = "1.0.0"
backend = "{backend}"
{architecture}
[capabilities]
stages = [{stages}]

[license]
spdx = "MIT"
commercial_use = "allowed"

[weights]
uri = "s3://models/whisper-test.tar"
sha256 = "{}"
"#,
            "a".repeat(64)
        ))
        .unwrap();
        ModelRegistry::from_manifests(vec![manifest.clone()], CompliancePolicy::default()).unwrap();
        manifest.binding()
    }

    #[test]
    fn validates_only_supported_native_stages_and_architecture() {
        let factory = CandleBackendFactory::new();
        factory
            .validate_stage(
                &binding(Some("whisper"), "native", &["asr"]),
                StageKind::Asr,
                None,
            )
            .unwrap();
        let error = factory
            .validate_stage(
                &binding(Some("qwen3_asr"), "native", &["asr"]),
                StageKind::Asr,
                None,
            )
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("does not implement architecture")
        );
        assert!(error.to_string().contains("Qwen3-ASR"));
        let error = factory
            .validate_stage(&binding(None, "native", &["asr"]), StageKind::Asr, None)
            .unwrap_err();
        assert!(error.to_string().contains("must declare architecture"));
        let error = factory
            .validate_stage(
                &binding(Some("whisper"), "native", &["diarization"]),
                StageKind::Diarization,
                None,
            )
            .unwrap_err();
        assert!(error.to_string().contains("only the asr stage"));
    }

    #[tokio::test]
    async fn build_reports_missing_or_invalid_assets_as_backend_errors() {
        let factory = CandleBackendFactory::new();
        let binding = binding(Some("whisper"), "native", &["asr"]);
        let options = BackendOptions::default();
        let error = factory
            .build_asr(binding.clone(), &options)
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("verified cached weights path"));

        let directory = tempfile::tempdir().unwrap();
        let options = BackendOptions {
            weights_path: Some(directory.path().to_path_buf()),
            ..BackendOptions::default()
        };
        let error = factory.build_asr(binding, &options).await.err().unwrap();
        assert!(error.to_string().contains("config.json"), "{error}");
    }

    #[test]
    fn native_whisper_policy_forwards_normalized_expected_languages_only_without_hint() {
        let policy = TranscribePolicy {
            expected_languages: Some(vec![
                "iw".into(),
                "EN-us".into(),
                "es_MX".into(),
                "he".into(),
            ]),
            ..TranscribePolicy::default()
        };
        assert_eq!(
            expected_languages_for_policy(&policy),
            Some(vec!["he".to_owned(), "en".to_owned(), "es".to_owned()])
        );
        let hinted = TranscribePolicy {
            language: Some("fr".into()),
            expected_languages: Some(vec!["en".into()]),
            ..TranscribePolicy::default()
        };
        assert_eq!(expected_languages_for_policy(&hinted), None);
    }

    #[test]
    fn candle_whisper_reports_ignored_keyterms_and_prompt_without_values() {
        let output = whisper::WhisperOutput {
            language: Some("en".into()),
            language_evidence: None,
            segments: Vec::new(),
            warnings: Vec::new(),
        };
        let policy = TranscribePolicy {
            keyterms: Some(vec![sap_domain::KeytermEntry::Plain("secret-term".into())]),
            prompt: Some("secret prompt".into()),
            ..TranscribePolicy::default()
        };
        let transcript = finalize_transcript(output, &policy);
        assert_eq!(
            transcript.warnings,
            vec![
                "candle whisper does not support keyterm biasing; keyterms ignored".to_owned(),
                "candle whisper does not support prompts; prompt ignored".to_owned(),
            ]
        );
        for warning in &transcript.warnings {
            assert!(!warning.contains("secret"));
        }
    }

    #[test]
    fn registers_behind_the_native_backend_kind() {
        let mut backends = BackendRegistry::with_sidecar();
        register(&mut backends);
        assert!(backends.factory(BackendKind::Native).is_some());
        assert!(backends.factory(BackendKind::Sidecar).is_some());
    }
}
