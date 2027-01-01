//! In-process tinyasr ASR backend behind the shared SAP stage contracts.
//!
//! tinyasr is pinned to an Apache-2.0 upstream commit and reads only checksum-verified
//! language packs present in the configured model artifact. Requests select a pack by
//! language/script, packs load lazily into a bounded cache, and inference runs in
//! blocking tasks under the shared panic/concurrency isolation wrappers.

pub mod catalog;
pub mod language;

mod pack;
mod transcript;

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sap_domain::Transcript;
use sap_processing::{
    AsrStage, AudioInput, BackendFactory, BackendOptions, BoundAsr, FaultIsolatedTranscriber,
    ModelBinding, ModelError, StageKind, StreamEvent, StreamingSession, TranscribeError,
    TranscribePolicy, Transcriber, decode_pcm16k, prepare_model_assets,
};
use tokio::sync::{mpsc, oneshot};

use catalog::PackCatalog;
use pack::{PackStore, PackStoreOptions};
use transcript::{events_to_stream_events, transcript_from_pieces};

const DEFAULT_QUEUE_TIMEOUT: Duration = Duration::from_secs(30);

/// Factory for the in-process `native` backend implemented with tinyasr.
#[derive(Debug, Clone)]
pub struct TinyAsrBackendFactory {
    max_concurrency: usize,
    queue_timeout: Duration,
    worker_threads: usize,
    max_loaded_packs: usize,
}

impl Default for TinyAsrBackendFactory {
    fn default() -> Self {
        Self::new()
    }
}

impl TinyAsrBackendFactory {
    /// Creates a factory with one in-flight job, one worker thread per pack, one cached pack,
    /// and a 30 second queue timeout.
    #[must_use]
    pub fn new() -> Self {
        Self {
            max_concurrency: 1,
            queue_timeout: DEFAULT_QUEUE_TIMEOUT,
            worker_threads: 1,
            max_loaded_packs: 1,
        }
    }

    /// Sets the in-flight blocking job limit and how long a request may wait for a permit.
    #[must_use]
    pub fn with_limits(mut self, max_concurrency: usize, queue_timeout: Duration) -> Self {
        self.max_concurrency = max_concurrency.max(1);
        self.queue_timeout = queue_timeout;
        self
    }

    /// Sets the maximum tinyasr worker threads used by each loaded pack.
    #[must_use]
    pub fn with_worker_threads(mut self, worker_threads: usize) -> Self {
        self.worker_threads = worker_threads.max(1);
        self
    }

    /// Sets how many language packs stay loaded in memory at once.
    #[must_use]
    pub fn with_max_loaded_packs(mut self, max_loaded_packs: usize) -> Self {
        self.max_loaded_packs = max_loaded_packs.max(1);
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
impl BackendFactory for TinyAsrBackendFactory {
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
                "the tinyasr native backend currently implements only the asr stage",
            ));
        }
        match binding.architecture.as_deref() {
            Some("tinyasr") => Ok(()),
            Some(other) => Err(Self::unavailable(
                binding,
                stage,
                format!(
                    "the tinyasr native backend does not implement architecture '{other}'; currently supported: tinyasr"
                ),
            )),
            None => Err(Self::unavailable(
                binding,
                stage,
                "native tinyasr models must declare architecture = \"tinyasr\" in their manifest",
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
                "tinyasr backend requires a verified cached weights path; ensure pipeline weights are prepared before building",
            ));
        };
        let assets = prepare_model_assets(weights_path)
            .map_err(|message| Self::unavailable(&binding, StageKind::Asr, message))?;
        let catalog = PackCatalog::bundled()
            .map_err(|message| Self::unavailable(&binding, StageKind::Asr, message))?;
        let store = PackStore::open(
            &assets,
            catalog,
            PackStoreOptions {
                max_loaded_packs: self.max_loaded_packs,
                worker_threads: self.worker_threads,
            },
        )
        .map_err(|message| Self::unavailable(&binding, StageKind::Asr, message))?;
        for language in &binding.capabilities.languages {
            store.resolve_language(Some(language)).map_err(|message| {
                Self::unavailable(
                    &binding,
                    StageKind::Asr,
                    format!("manifest language '{language}' cannot be served: {message}"),
                )
            })?;
        }
        let inner: Box<dyn Transcriber> = Box::new(TinyAsrTranscriber {
            store: Arc::new(store),
        });
        let isolated =
            FaultIsolatedTranscriber::new(inner, self.max_concurrency, self.queue_timeout);
        Ok(Box::new(BoundAsr::new(binding, Box::new(isolated))))
    }
}

struct TinyAsrTranscriber {
    store: Arc<PackStore>,
}

#[async_trait]
impl Transcriber for TinyAsrTranscriber {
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
        let store = self.store.clone();
        let language = policy.language.clone();
        let warnings = biasing_warnings(policy);
        let join = tokio::task::spawn_blocking(move || {
            sap_telemetry::usage::measure_in_process(
                "transcribe",
                "tinyasr",
                None,
                audio_seconds,
                false,
                sap_telemetry::BatchBasis::AudioSeconds,
                || transcribe_blocking(store, language.as_deref(), &samples, warnings),
            )
            .map(|(transcript, _report)| transcript)
        });
        match join.await {
            Ok(Ok(transcript)) => Ok(transcript),
            Ok(Err(message)) => Err(TranscribeError::new(format!("tinyasr failed: {message}"))),
            Err(error) => Err(TranscribeError::new(format!(
                "tinyasr task failed: {error}"
            ))),
        }
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    async fn open_stream(
        &self,
        language: Option<&str>,
    ) -> Result<Box<dyn StreamingSession>, TranscribeError> {
        let store = self.store.clone();
        let requested = language.map(str::to_owned);
        let loaded =
            tokio::task::spawn_blocking(move || store.load_pack_for_language(requested.as_deref()))
                .await
                .map_err(|error| {
                    TranscribeError::new(format!("tinyasr pack load task failed: {error}"))
                })?
                .map_err(|error| TranscribeError::new(format!("tinyasr failed: {error}")))?;
        let (match_, pack) = loaded;
        let (sender, mut receiver) = mpsc::channel(8);
        let (ready_tx, ready_rx) = oneshot::channel();
        let store_for_worker = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let language = match_.model_code;
            let report_language = match_.transcript_language;
            let pack_id = match_.pack_id;
            let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                tinyasr::Session::new(&pack.models, &language, tinyasr::Options::default())
            }));
            let mut session = match started {
                Ok(Ok(session)) => {
                    let _ = ready_tx.send(Ok(()));
                    session
                }
                Ok(Err(error)) => {
                    let _ = ready_tx.send(Err(format!(
                        "tinyasr failed to start streaming session: {error}"
                    )));
                    return;
                }
                Err(_) => {
                    store_for_worker.evict_pack(&pack_id);
                    let _ = ready_tx.send(Err(
                        "tinyasr panicked while starting streaming session".into()
                    ));
                    return;
                }
            };
            while let Some(command) = receiver.blocking_recv() {
                match command {
                    StreamCommand::Push { pcm, respond } => {
                        let events = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let events = session.push(&pcm);
                            events_to_stream_events(events, &report_language)
                        }));
                        match events {
                            Ok(events) => {
                                if respond.send(Ok(events)).is_err() {
                                    break;
                                }
                            }
                            Err(_) => {
                                store_for_worker.evict_pack(&pack_id);
                                let _ = respond.send(Err(TranscribeError::new(
                                    "tinyasr panicked during streaming inference",
                                )));
                                break;
                            }
                        }
                    }
                    StreamCommand::Finish { respond } => {
                        let events = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let events = session.finish();
                            events_to_stream_events(events, &report_language)
                        }));
                        match events {
                            Ok(events) => {
                                let _ = respond.send(Ok(events));
                            }
                            Err(_) => {
                                store_for_worker.evict_pack(&pack_id);
                                let _ = respond.send(Err(TranscribeError::new(
                                    "tinyasr panicked while finishing streaming session",
                                )));
                            }
                        }
                        break;
                    }
                }
            }
        });
        ready_rx
            .await
            .map_err(|_| TranscribeError::new("tinyasr streaming worker failed to start"))?
            .map_err(TranscribeError::new)?;
        Ok(Box::new(TinyAsrStreamingSession {
            sender,
            finished: false,
            last_first_text_ms: None,
        }))
    }
}

fn transcribe_blocking(
    store: Arc<PackStore>,
    language: Option<&str>,
    samples: &[f32],
    warnings: Vec<String>,
) -> Result<Transcript, String> {
    let (match_, pack) = store.load_pack_for_language(language)?;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut transcription =
            tinyasr::Transcription::new(&pack.models, &match_.model_code, tinyasr::DEFAULT_BEAM)
                .map_err(|error| {
                    format!(
                        "cannot select language '{}' in tinyasr: {error}",
                        match_.model_code
                    )
                })?;
        transcription.push(samples);
        transcription.finish();
        let pieces = transcription.collect::<Vec<_>>();
        Ok::<_, String>(transcript_from_pieces(
            &match_.transcript_language,
            pieces,
            warnings,
        ))
    }));
    match result {
        Ok(Ok(transcript)) => Ok(transcript),
        Ok(Err(error)) => Err(error),
        Err(_) => {
            store.evict_pack(&match_.pack_id);
            Err(format!(
                "tinyasr panicked while transcribing language '{}'",
                match_.transcript_language
            ))
        }
    }
}

fn biasing_warnings(policy: &TranscribePolicy) -> Vec<String> {
    let mut warnings = Vec::new();
    if policy.has_keyterms() {
        warnings.push("tinyasr does not support keyterm biasing; keyterms ignored".into());
    }
    if policy.has_prompt() {
        warnings.push("tinyasr does not support prompts; prompt ignored".into());
    }
    warnings
}

enum StreamCommand {
    Push {
        pcm: Vec<f32>,
        respond: oneshot::Sender<Result<Vec<StreamEvent>, TranscribeError>>,
    },
    Finish {
        respond: oneshot::Sender<Result<Vec<StreamEvent>, TranscribeError>>,
    },
}

struct TinyAsrStreamingSession {
    sender: mpsc::Sender<StreamCommand>,
    finished: bool,
    last_first_text_ms: Option<u64>,
}

#[async_trait]
impl StreamingSession for TinyAsrStreamingSession {
    /// Sends one chunk of 16 kHz mono PCM and returns events emitted for it.
    async fn push_pcm(&mut self, pcm: &[i16]) -> Result<Vec<StreamEvent>, TranscribeError> {
        self.last_first_text_ms = None;
        if self.finished {
            return Ok(Vec::new());
        }
        let started = Instant::now();
        let pcm: Vec<f32> = pcm
            .iter()
            .map(|sample| f32::from(*sample) / 32768.0)
            .collect();
        let (respond, response) = oneshot::channel();
        self.sender
            .send(StreamCommand::Push { pcm, respond })
            .await
            .map_err(|_| TranscribeError::new("tinyasr streaming session is closed"))?;
        let events = response
            .await
            .map_err(|_| TranscribeError::new("tinyasr streaming worker stopped"))??;
        if events.iter().any(|event| match event {
            StreamEvent::Partial { text } | StreamEvent::Final { text, .. } => !text.is_empty(),
            StreamEvent::TurnEnd => false,
        }) {
            self.last_first_text_ms =
                Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
        }
        Ok(events)
    }

    async fn finish(&mut self) -> Result<Vec<StreamEvent>, TranscribeError> {
        self.last_first_text_ms = None;
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;
        let (respond, response) = oneshot::channel();
        self.sender
            .send(StreamCommand::Finish { respond })
            .await
            .map_err(|_| TranscribeError::new("tinyasr streaming session is closed"))?;
        response
            .await
            .map_err(|_| TranscribeError::new("tinyasr streaming worker stopped"))?
    }

    fn last_first_text_ms(&self) -> Option<u64> {
        self.last_first_text_ms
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
id = "tinyasr-test"
version = "1.0.0"
backend = "{backend}"
{architecture}
[capabilities]
stages = [{stages}]

[license]
spdx = "Apache-2.0"
commercial_use = "allowed"

[weights]
uri = "s3://models/tinyasr-test.tar"
sha256 = "{}"
"#,
            "a".repeat(64)
        ))
        .unwrap();
        ModelRegistry::from_manifests(vec![manifest.clone()], CompliancePolicy::default()).unwrap();
        manifest.binding()
    }

    #[test]
    fn validates_only_tinyasr_asr_architecture() {
        let factory = TinyAsrBackendFactory::new();
        factory
            .validate_stage(
                &binding(Some("tinyasr"), "native", &["asr"]),
                StageKind::Asr,
                None,
            )
            .unwrap();
        let error = factory
            .validate_stage(
                &binding(Some("whisper"), "native", &["asr"]),
                StageKind::Asr,
                None,
            )
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("does not implement architecture")
        );
        let error = factory
            .validate_stage(&binding(None, "native", &["asr"]), StageKind::Asr, None)
            .unwrap_err();
        assert!(error.to_string().contains("must declare architecture"));
        let error = factory
            .validate_stage(
                &binding(Some("tinyasr"), "native", &["diarization"]),
                StageKind::Diarization,
                None,
            )
            .unwrap_err();
        assert!(error.to_string().contains("only the asr stage"));
    }

    #[tokio::test]
    async fn build_reports_missing_or_invalid_assets_as_backend_errors() {
        let factory = TinyAsrBackendFactory::new();
        let binding = binding(Some("tinyasr"), "native", &["asr"]);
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
        assert!(error.to_string().contains("silero_vad.onnx"), "{error}");
    }

    #[test]
    fn factory_limits_are_clamped_to_at_least_one() {
        let factory = TinyAsrBackendFactory::new()
            .with_limits(0, Duration::from_millis(1))
            .with_worker_threads(0)
            .with_max_loaded_packs(0);
        assert_eq!(factory.max_concurrency, 1);
        assert_eq!(factory.worker_threads, 1);
        assert_eq!(factory.max_loaded_packs, 1);
        assert_eq!(factory.kind(), BackendKind::Native);
    }

    #[tokio::test]
    async fn open_stream_maps_missing_unsupported_and_bad_pack_errors() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("silero_vad.onnx"), b"vad").unwrap();
        std::fs::write(directory.path().join("kk-ky.tzf"), b"not a model").unwrap();
        let catalog = pack::fixture_catalog(b"vad", &[("kk-ky", "kk", b"not a model")]);
        let store = PackStore::open(
            directory.path(),
            catalog,
            PackStoreOptions {
                max_loaded_packs: 1,
                worker_threads: 1,
            },
        )
        .unwrap();
        let transcriber = TinyAsrTranscriber {
            store: Arc::new(store),
        };
        let missing = transcriber.open_stream(None).await.err().unwrap();
        assert!(
            missing
                .to_string()
                .contains("requires an explicit language"),
            "{missing}"
        );
        assert!(missing.to_string().contains("kk"), "{missing}");
        let unsupported = transcriber.open_stream(Some("fr")).await.err().unwrap();
        assert!(
            unsupported.to_string().contains("does not support"),
            "{unsupported}"
        );
        assert!(unsupported.to_string().contains("fr"), "{unsupported}");
        let bad_pack = transcriber.open_stream(Some("kk")).await.err().unwrap();
        assert!(bad_pack.to_string().contains("kk-ky"), "{bad_pack}");
        assert!(bad_pack.to_string().contains("tinyasr"), "{bad_pack}");
    }

    #[tokio::test]
    async fn streaming_session_resets_first_text_latency_and_handles_lifecycle() {
        let (sender, mut receiver) = mpsc::channel(8);
        let worker = tokio::spawn(async move {
            let mut pushes = 0;
            while let Some(command) = receiver.recv().await {
                match command {
                    StreamCommand::Push { respond, .. } => {
                        pushes += 1;
                        let events = match pushes {
                            1 => vec![StreamEvent::Partial {
                                text: "hello".into(),
                            }],
                            2 => Vec::new(),
                            _ => vec![StreamEvent::Final {
                                text: "hello.".into(),
                                language: Some("en".into()),
                            }],
                        };
                        let _ = respond.send(Ok(events));
                    }
                    StreamCommand::Finish { respond } => {
                        let _ = respond.send(Ok(vec![StreamEvent::Final {
                            text: "done".into(),
                            language: Some("en".into()),
                        }]));
                        break;
                    }
                }
            }
        });
        let mut session = TinyAsrStreamingSession {
            sender,
            finished: false,
            last_first_text_ms: Some(999),
        };
        let first = session.push_pcm(&[0]).await.unwrap();
        assert!(matches!(first.as_slice(), [StreamEvent::Partial { .. }]));
        assert!(
            session
                .last_first_text_ms()
                .is_some_and(|value| value < 999)
        );
        let second = session.push_pcm(&[0]).await.unwrap();
        assert!(second.is_empty());
        assert_eq!(session.last_first_text_ms(), None);
        let third = session.push_pcm(&[0]).await.unwrap();
        assert!(matches!(third.as_slice(), [StreamEvent::Final { .. }]));
        assert!(session.last_first_text_ms().is_some());
        let finished = session.finish().await.unwrap();
        assert_eq!(finished.len(), 1);
        assert_eq!(session.last_first_text_ms(), None);
        assert!(session.finish().await.unwrap().is_empty());
        assert!(session.push_pcm(&[0]).await.unwrap().is_empty());
        worker.await.unwrap();
    }
}
