//! Runs corpus recordings through the production multi-model pipeline.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use sap_domain::{Transcript, TranscriptStatus, Utterance, Word};
use sap_processing::{
    AudioInput, ChunkedTranscriber, MultiModelTranscriber, PARAKEET_LANGUAGES,
    PrimaryHttpTranscriber, QWEN3_LANGUAGES, SecondaryHttpTranscriber, TertiaryHttpTranscriber,
    TranscribePolicy, Transcriber, WHISPER_LANGUAGES, WeightedHypothesis, rover_vote_hypotheses,
};
use serde::{Deserialize, Serialize};

use crate::capture::{Capture, CapturedTranscript, RecordingTranscriber, SystemResult};
use crate::manifest::Corpus;

/// Production model service family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelKind {
    /// Qwen3 OpenAI-compatible chat completions.
    Primary,
    /// sherpa-onnx Whisper service.
    Secondary,
    /// sherpa-onnx Parakeet service.
    Tertiary,
}

/// One model in the evaluated pipeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelConfig {
    /// Label used in reports.
    pub name: String,
    /// Model family and protocol.
    pub kind: ModelKind,
    /// Model identifier or version chosen by the operator.
    pub version: String,
    /// Base URL of the model service.
    pub url: String,
    /// Weight passed to the production consensus.
    pub weight: f32,
}

/// Runner configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunnerConfig {
    /// Window size used by the production chunking layer.
    #[serde(default = "default_window_ms")]
    pub window_ms: u64,
    /// Arbitrary decode or runtime settings recorded with the run.
    #[serde(default)]
    pub settings: serde_json::Value,
    /// Models and their voting weights.
    pub models: Vec<ModelConfig>,
}

fn default_window_ms() -> u64 {
    30_000
}

impl RunnerConfig {
    /// Loads and validates a runner configuration.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, RunConfigError> {
        let bytes = std::fs::read(path)?;
        let config: Self = serde_json::from_slice(&bytes)?;
        config.validate()?;
        Ok(config)
    }

    /// Checks names, endpoints, weights, and window size.
    pub fn validate(&self) -> Result<(), RunConfigError> {
        if self.window_ms < 1_000 {
            return Err(RunConfigError::Invalid(
                "window_ms must be at least 1000".into(),
            ));
        }
        if self.models.is_empty() {
            return Err(RunConfigError::Invalid(
                "at least one model is required".into(),
            ));
        }
        let mut names = BTreeSet::new();
        for model in &self.models {
            if model.name.trim().is_empty() || model.name == "consensus" {
                return Err(RunConfigError::Invalid(format!(
                    "invalid model name {:?}",
                    model.name
                )));
            }
            if !names.insert(&model.name) {
                return Err(RunConfigError::Invalid(format!(
                    "duplicate model name {:?}",
                    model.name
                )));
            }
            if model.version.trim().is_empty() {
                return Err(RunConfigError::Invalid(format!(
                    "model {:?} needs a version",
                    model.name
                )));
            }
            if model.url.trim().is_empty() {
                return Err(RunConfigError::Invalid(format!(
                    "model {:?} needs a URL",
                    model.name
                )));
            }
            if !model.weight.is_finite() || model.weight <= 0.0 {
                return Err(RunConfigError::Invalid(format!(
                    "model {:?} needs a positive finite weight",
                    model.name
                )));
            }
        }
        Ok(())
    }
}

/// Recorded settings for one model in a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelSpec {
    /// Label used in reports.
    pub name: String,
    /// Model family and protocol.
    pub kind: ModelKind,
    /// Model identifier or version.
    pub version: String,
    /// Service base URL.
    pub url: String,
    /// Consensus weight.
    pub weight: f32,
}

/// Complete saved run, including item-level hypotheses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    /// Corpus version evaluated.
    pub corpus_version: String,
    /// Production chunk size.
    pub window_ms: u64,
    /// Recorded decode or runtime settings.
    pub settings: serde_json::Value,
    /// Models used for this run.
    pub models: Vec<ModelSpec>,
    /// Item results by system name (`consensus` plus model labels).
    pub systems: BTreeMap<String, BTreeMap<String, SystemResult>>,
}

/// Runs an openly configured model set against every corpus item.
#[tracing::instrument(skip_all, level = "debug", fields(items = corpus.items.len(), models = config.models.len()))]
pub async fn run_corpus(
    corpus: &Corpus,
    data_dir: impl AsRef<Path>,
    config: &RunnerConfig,
) -> Result<RunRecord, RunError> {
    config.validate()?;
    let data_dir = data_dir.as_ref();
    let mut models = Vec::new();
    for model in &config.models {
        let inner: Box<dyn Transcriber> = match model.kind {
            ModelKind::Primary => Box::new(PrimaryHttpTranscriber::new(model.url.clone())),
            ModelKind::Secondary => Box::new(SecondaryHttpTranscriber::new(model.url.clone())),
            ModelKind::Tertiary => Box::new(TertiaryHttpTranscriber::new(model.url.clone())),
        };
        models.push((
            ModelSpec {
                name: model.name.clone(),
                kind: model.kind,
                version: model.version.clone(),
                url: model.url.clone(),
                weight: model.weight,
            },
            inner,
        ));
    }
    run_with_transcribers(
        corpus,
        data_dir,
        config.window_ms,
        config.settings.clone(),
        models,
    )
    .await
}

/// Runs supplied transcribers, allowing tests to avoid network model services.
#[tracing::instrument(skip_all, level = "debug", fields(models = models.len(), window_ms))]
pub async fn run_with_transcribers(
    corpus: &Corpus,
    data_dir: &Path,
    window_ms: u64,
    settings: serde_json::Value,
    models: Vec<(ModelSpec, Box<dyn Transcriber>)>,
) -> Result<RunRecord, RunError> {
    if window_ms < 1_000 {
        return Err(RunError::InvalidWindow(window_ms));
    }
    if models.is_empty() {
        return Err(RunError::NoModels);
    }

    let mut captured = Vec::new();
    let mut weighted = Vec::new();
    let mut specs = Vec::new();
    for (spec, inner) in models {
        let capture = Capture::default();
        captured.push((spec.name.clone(), capture.clone()));
        weighted.push((
            Box::new(RecordingTranscriber::new(inner, capture)) as Box<dyn Transcriber>,
            spec.weight,
        ));
        specs.push(spec);
    }
    let base: Box<dyn Transcriber> = if weighted.len() == 1 {
        weighted.remove(0).0
    } else {
        Box::new(MultiModelTranscriber::new(weighted))
    };
    let consensus_capture = Capture::default();
    let transcriber = RecordingTranscriber::new(
        Box::new(ChunkedTranscriber::new(base, window_ms)),
        consensus_capture.clone(),
    );

    let mut systems: BTreeMap<String, BTreeMap<String, SystemResult>> = specs
        .iter()
        .map(|spec| (spec.name.clone(), BTreeMap::new()))
        .collect();
    systems.insert("consensus".into(), BTreeMap::new());

    for item in &corpus.items {
        for (_, capture) in &captured {
            capture.clear();
        }
        consensus_capture.clear();

        let path = data_dir.join(&item.audio.path);
        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|source| RunError::ReadAudio {
                id: item.id.clone(),
                path: path.clone(),
                source,
            })?;
        let language = unique_language(item);
        let policy = TranscribePolicy {
            language,
            ..TranscribePolicy::default()
        };
        let _ = transcriber
            .transcribe(
                AudioInput {
                    bytes: &bytes,
                    media_type: media_type(&item.audio.path),
                },
                &policy,
            )
            .await;

        for (name, capture) in &captured {
            systems
                .get_mut(name)
                .expect("model system exists")
                .insert(item.id.clone(), capture.result());
        }
        systems
            .get_mut("consensus")
            .expect("consensus system exists")
            .insert(item.id.clone(), consensus_capture.result());
    }

    Ok(RunRecord {
        corpus_version: corpus.version.clone(),
        window_ms,
        settings,
        models: specs,
        systems,
    })
}

/// Recomputes consensus from saved word-level hypotheses with new voting weights.
#[tracing::instrument(skip_all, level = "debug")]
pub fn rescore_with_config(
    run: &RunRecord,
    config: &RunnerConfig,
) -> Result<RunRecord, RescoreError> {
    config.validate()?;
    let run_names: BTreeSet<&str> = run.models.iter().map(|model| model.name.as_str()).collect();
    let config_names: BTreeSet<&str> = config
        .models
        .iter()
        .map(|model| model.name.as_str())
        .collect();
    if let Some(name) = config_names.difference(&run_names).next() {
        return Err(RescoreError::UnknownModel((*name).to_owned()));
    }
    if let Some(name) = run_names.difference(&config_names).next() {
        return Err(RescoreError::MissingModel((*name).to_owned()));
    }
    let weights: BTreeMap<&str, f32> = config
        .models
        .iter()
        .map(|model| (model.name.as_str(), model.weight))
        .collect();
    let mut rescored = run.clone();
    for spec in &mut rescored.models {
        spec.weight = weights[spec.name.as_str()];
    }

    let item_ids: BTreeSet<String> = run
        .systems
        .values()
        .flat_map(|items| items.keys().cloned())
        .collect();
    let mut consensus_results = BTreeMap::new();
    for item_id in item_ids {
        let mut chunks_by_index: BTreeMap<usize, Vec<WeightedHypothesis>> = BTreeMap::new();
        for spec in &rescored.models {
            let Some(result) = run
                .systems
                .get(&spec.name)
                .and_then(|systems| systems.get(&item_id))
            else {
                continue;
            };
            if result.chunks.is_empty() {
                if result.transcript.is_some() {
                    return Err(RescoreError::MissingHypotheses {
                        item: item_id,
                        system: spec.name.clone(),
                    });
                }
                continue;
            }
            for chunk in &result.chunks {
                chunks_by_index
                    .entry(chunk.index)
                    .or_default()
                    .push(WeightedHypothesis {
                        transcript: transcript_from_chunk(chunk),
                        weight: spec.weight,
                        supported_languages: model_languages(spec.kind),
                    });
            }
        }

        let consensus = if chunks_by_index.is_empty() {
            SystemResult {
                transcript: None,
                error: Some("no usable model hypotheses".into()),
                chunks: Vec::new(),
            }
        } else {
            let mut texts = Vec::new();
            let mut words = Vec::new();
            let mut qa_utterances = Vec::new();
            let mut language = None;
            let mut failure = None;
            for hypotheses in chunks_by_index.into_values() {
                let mut voted = match rover_vote_hypotheses(hypotheses) {
                    Ok(transcript) => transcript,
                    Err(error) => {
                        failure = Some(error.to_string());
                        break;
                    }
                };
                if language.is_none() {
                    language = voted.language.take();
                }
                let chunk = CapturedTranscript::from_transcript(0, &voted);
                if !chunk.text.is_empty() {
                    texts.push(chunk.text);
                }
                words.extend(chunk.words);
                qa_utterances.extend(chunk.qa_utterances);
            }
            if let Some(error) = failure {
                SystemResult {
                    transcript: None,
                    error: Some(error),
                    chunks: Vec::new(),
                }
            } else {
                let text = texts.join(" ");
                SystemResult {
                    transcript: Some(text.clone()),
                    error: None,
                    chunks: vec![CapturedTranscript {
                        index: 0,
                        language,
                        text,
                        words,
                        qa_utterances,
                    }],
                }
            }
        };
        consensus_results.insert(item_id, consensus);
    }
    rescored
        .systems
        .insert("consensus".into(), consensus_results);
    Ok(rescored)
}

fn model_languages(kind: ModelKind) -> Option<&'static [&'static str]> {
    Some(match kind {
        ModelKind::Primary => QWEN3_LANGUAGES,
        ModelKind::Secondary => WHISPER_LANGUAGES,
        ModelKind::Tertiary => PARAKEET_LANGUAGES,
    })
}

fn transcript_from_chunk(chunk: &CapturedTranscript) -> Transcript {
    let mut words = chunk.words.clone();
    if words.is_empty() && !chunk.text.trim().is_empty() {
        words = chunk
            .text
            .split_whitespace()
            .map(|word| Word {
                start_ms: 0,
                end_ms: 0,
                text: word.to_owned(),
                confidence: None,
                estimated: true,
            })
            .collect();
    }
    let start_ms = words.first().map_or(0, |word| word.start_ms);
    let end_ms = words.last().map_or(0, |word| word.end_ms);
    let utterances = if words.is_empty() {
        Vec::new()
    } else {
        vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms,
            end_ms,
            text: chunk.text.clone(),
            speaker: None,
            words,
            agreement_score: None,
            flagged_for_review: false,
            contested_spans: Vec::new(),
        }]
    };
    Transcript {
        status: TranscriptStatus::Final,
        language: chunk.language.clone(),
        utterances,
    }
}

fn unique_language(item: &crate::manifest::Item) -> Option<String> {
    let languages: BTreeSet<&str> = item
        .reference
        .segments
        .iter()
        .map(|segment| segment.language.as_str())
        .collect();
    (languages.len() == 1).then(|| languages.into_iter().next().unwrap_or_default().to_owned())
}

fn media_type(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "wav" => "audio/wav",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" | "opus" => "audio/ogg",
        "m4a" | "mp4" => "audio/mp4",
        _ => "application/octet-stream",
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RescoreError {
    /// The runner configuration is invalid.
    #[error(transparent)]
    Config(#[from] RunConfigError),
    /// Configuration names a model that the saved run does not contain.
    #[error("configuration model {0:?} is not present in the saved run")]
    UnknownModel(String),
    /// The saved run contains a model missing from the configuration.
    #[error("saved run model {0:?} is missing from the configuration")]
    MissingModel(String),
    /// A saved result has no word-level hypotheses to re-vote.
    #[error(
        "saved run has no word-level hypotheses for item {item:?} system {system:?}; rerun the corpus to capture them"
    )]
    MissingHypotheses {
        /// Item identifier.
        item: String,
        /// Model system name.
        system: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum RunConfigError {
    /// Configuration could not be read.
    #[error("cannot read runner configuration: {0}")]
    Io(#[from] std::io::Error),
    /// Configuration is not valid JSON.
    #[error("invalid runner configuration JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// Configuration violates a runner rule.
    #[error("invalid runner configuration: {0}")]
    Invalid(String),
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// The runner configuration is invalid.
    #[error(transparent)]
    Config(#[from] RunConfigError),
    /// No models were supplied.
    #[error("at least one model is required")]
    NoModels,
    /// Chunk window is too small.
    #[error("window_ms must be at least 1000, got {0}")]
    InvalidWindow(u64),
    /// An audio file could not be read.
    #[error("cannot read audio for item {id:?} at {path:?}: {source}")]
    ReadAudio {
        /// Item identifier.
        id: String,
        /// Resolved media path.
        path: std::path::PathBuf,
        /// File system error.
        source: std::io::Error,
    },
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use sap_domain::{Transcript, TranscriptStatus, Utterance, Word};
    use sap_processing::TranscribeError;

    use super::*;
    use crate::manifest::{
        Access, AudioSource, Item, License, Origin, Reference, ReferenceKind, Segment, Split,
    };

    struct Fixed {
        text: String,
        fail: bool,
    }

    #[async_trait]
    impl Transcriber for Fixed {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            if self.fail {
                return Err(TranscribeError("model unavailable".into()));
            }
            let words = self
                .text
                .split_whitespace()
                .enumerate()
                .map(|(index, word)| Word {
                    start_ms: u64::try_from(index * 100).unwrap(),
                    end_ms: u64::try_from(index * 100 + 100).unwrap(),
                    text: format!(" {word}"),
                    confidence: Some(1.0),
                    estimated: false,
                })
                .collect();
            Ok(Transcript {
                status: TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 1_000,
                    text: self.text.clone(),
                    speaker: None,
                    words,
                    agreement_score: None,
                    flagged_for_review: false,
                    contested_spans: Vec::new(),
                }],
            })
        }
    }

    fn corpus() -> Corpus {
        Corpus {
            schema: 1,
            version: "v1".into(),
            items: vec![Item {
                id: "one".into(),
                domain: "misc".into(),
                session: "s1".into(),
                split: Split::Test,
                access: Access::Restricted,
                origin: Origin::Natural,
                audio: AudioSource {
                    path: "one.wav".into(),
                    url: None,
                    sha256: "a".repeat(64),
                },
                source: None,
                license: License {
                    spdx: "LicenseRef-test".into(),
                    url: String::new(),
                    attribution: String::new(),
                },
                reference: Reference {
                    kind: ReferenceKind::HumanVerified,
                    segments: vec![Segment {
                        language: "en".into(),
                        text: "hello".into(),
                    }],
                },
            }],
            coverage: None,
        }
    }

    fn spec(name: &str, weight: f32) -> ModelSpec {
        ModelSpec {
            name: name.into(),
            kind: ModelKind::Secondary,
            version: "test-1".into(),
            url: "http://example.test".into(),
            weight,
        }
    }

    fn model_config(name: &str, weight: f32) -> ModelConfig {
        ModelConfig {
            name: name.into(),
            kind: ModelKind::Secondary,
            version: "test-1".into(),
            url: "http://example.test".into(),
            weight,
        }
    }

    fn write_audio(path: &Path) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for index in 0..32_000 {
            let t = (index % 16_000) as f32 / 16_000.0;
            let envelope = 0.5 + 0.5 * (2.0 * std::f32::consts::PI * 4.0 * t).sin();
            let f0 = 120.0 + 30.0 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
            let tone = 0.7 * (2.0 * std::f32::consts::PI * f0 * t).sin()
                + 0.3 * (2.0 * std::f32::consts::PI * 2.0 * f0 * t).sin()
                + 0.2 * (2.0 * std::f32::consts::PI * 3.0 * f0 * t).sin();
            let sample = (tone * envelope * 0.6).clamp(-1.0, 1.0) * f32::from(i16::MAX);
            writer.write_sample(sample as i16).unwrap();
        }
        writer.finalize().unwrap();
    }

    async fn run(model_fail: bool) -> RunRecord {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("one.wav");
        write_audio(&path);
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![
            (
                spec("first", 1.0),
                Box::new(Fixed {
                    text: "hello".into(),
                    fail: model_fail,
                }),
            ),
            (
                spec("second", 1.0),
                Box::new(Fixed {
                    text: "hello".into(),
                    fail: false,
                }),
            ),
        ];
        run_with_transcribers(
            &corpus(),
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn captures_chunks_for_models_and_consensus() {
        let record = run(false).await;
        let first = &record.systems["first"]["one"];
        let consensus = &record.systems["consensus"]["one"];
        assert_eq!(first.transcript.as_deref(), Some("hello hello"));
        assert_eq!(consensus.transcript.as_deref(), Some("hello hello"));
        assert!(first.is_usable());
    }

    #[tokio::test]
    async fn failed_model_is_excluded_while_consensus_succeeds() {
        let record = run(true).await;
        assert!(record.systems["first"]["one"].error.is_some());
        assert!(!record.systems["first"]["one"].is_usable());
        assert!(record.systems["consensus"]["one"].is_usable());
    }

    #[tokio::test]
    async fn all_models_failing_fails_consensus() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("one.wav");
        write_audio(&path);
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![(
            spec("first", 1.0),
            Box::new(Fixed {
                text: "hello".into(),
                fail: true,
            }),
        )];
        let record = run_with_transcribers(
            &corpus(),
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
        )
        .await
        .unwrap();
        assert!(record.systems["first"]["one"].error.is_some());
        assert!(record.systems["consensus"]["one"].error.is_some());
        assert!(!record.systems["consensus"]["one"].is_usable());
    }

    #[tokio::test]
    async fn rescore_revotes_saved_hypotheses_with_changed_weights() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("one.wav");
        write_audio(&path);
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![
            (
                spec("first", 1.0),
                Box::new(Fixed {
                    text: "hello".into(),
                    fail: false,
                }),
            ),
            (
                spec("second", 1.0),
                Box::new(Fixed {
                    text: "world".into(),
                    fail: false,
                }),
            ),
        ];
        let record = run_with_transcribers(
            &corpus(),
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
        )
        .await
        .unwrap();
        assert_eq!(
            record.systems["consensus"]["one"].transcript.as_deref(),
            Some("hello hello")
        );
        assert!(
            record.systems["first"]["one"]
                .chunks
                .iter()
                .all(|chunk| !chunk.words.is_empty())
        );

        let saved = serde_json::to_string(&record).unwrap();
        let loaded: RunRecord = serde_json::from_str(&saved).unwrap();
        let config = RunnerConfig {
            window_ms: 1_000,
            settings: serde_json::Value::Null,
            models: vec![model_config("first", 1.0), model_config("second", 2.0)],
        };
        let rescored = rescore_with_config(&loaded, &config).unwrap();
        assert_eq!(
            rescored.systems["consensus"]["one"].transcript.as_deref(),
            Some("world world")
        );
        assert_eq!(rescored.models[1].weight, 2.0);
    }

    #[tokio::test]
    async fn decoder_failure_does_not_record_models_as_usable() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("one.wav"), b"not a wav file").unwrap();
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![
            (
                spec("first", 1.0),
                Box::new(Fixed {
                    text: "hello".into(),
                    fail: false,
                }),
            ),
            (
                spec("second", 1.0),
                Box::new(Fixed {
                    text: "hello".into(),
                    fail: false,
                }),
            ),
        ];
        let record = run_with_transcribers(
            &corpus(),
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
        )
        .await
        .unwrap();
        for name in ["first", "second"] {
            let result = &record.systems[name]["one"];
            assert!(result.transcript.is_none(), "{name}");
            assert!(result.error.is_none(), "{name}");
            assert!(!result.is_usable(), "{name}");
        }
        let consensus = &record.systems["consensus"]["one"];
        assert!(consensus.error.is_some());
        assert!(!consensus.is_usable());
    }

    #[test]
    fn rescore_filters_models_unsupported_for_consensus_language() {
        use crate::capture::{CapturedTranscript, SystemResult};
        let word = |text: &str| Word {
            start_ms: 0,
            end_ms: 100,
            text: text.into(),
            confidence: Some(0.9),
            estimated: false,
        };
        let mut run = RunRecord {
            corpus_version: "v1".into(),
            window_ms: 1_000,
            settings: serde_json::Value::Null,
            models: vec![
                ModelSpec {
                    kind: ModelKind::Primary,
                    ..spec("qwen", 1.0)
                },
                ModelSpec {
                    kind: ModelKind::Tertiary,
                    ..spec("parakeet", 1.0)
                },
            ],
            systems: BTreeMap::new(),
        };
        for (name, language, text) in [("qwen", "zh", "你好"), ("parakeet", "en", "hello")] {
            run.systems.insert(
                name.into(),
                BTreeMap::from([(
                    "one".into(),
                    SystemResult {
                        transcript: Some(text.into()),
                        error: None,
                        chunks: vec![CapturedTranscript {
                            index: 0,
                            language: Some(language.into()),
                            text: text.into(),
                            words: vec![word(text)],
                            qa_utterances: Vec::new(),
                        }],
                    },
                )]),
            );
        }
        let config = RunnerConfig {
            window_ms: 1_000,
            settings: serde_json::Value::Null,
            models: vec![
                ModelConfig {
                    kind: ModelKind::Primary,
                    ..model_config("qwen", 1.0)
                },
                ModelConfig {
                    kind: ModelKind::Tertiary,
                    ..model_config("parakeet", 1.0)
                },
            ],
        };
        let rescored = rescore_with_config(&run, &config).unwrap();
        assert_eq!(
            rescored.systems["consensus"]["one"].transcript.as_deref(),
            Some("你好")
        );
    }

    #[test]
    fn rescore_accepts_saved_chunks_without_words() {
        use crate::capture::{CapturedTranscript, SystemResult};
        let run = RunRecord {
            corpus_version: "v1".into(),
            window_ms: 1_000,
            settings: serde_json::Value::Null,
            models: vec![spec("legacy", 1.0)],
            systems: BTreeMap::from([(
                "legacy".into(),
                BTreeMap::from([(
                    "one".into(),
                    SystemResult {
                        transcript: Some("hello".into()),
                        error: None,
                        chunks: vec![CapturedTranscript {
                            index: 0,
                            language: Some("en".into()),
                            text: "hello".into(),
                            words: Vec::new(),
                            qa_utterances: Vec::new(),
                        }],
                    },
                )]),
            )]),
        };
        let config = RunnerConfig {
            window_ms: 1_000,
            settings: serde_json::Value::Null,
            models: vec![model_config("legacy", 1.0)],
        };
        let rescored = rescore_with_config(&run, &config).unwrap();
        assert_eq!(
            rescored.systems["consensus"]["one"].transcript.as_deref(),
            Some("hello")
        );
    }

    #[test]
    fn configuration_rejects_bad_weights_and_reserved_names() {
        let base = RunnerConfig {
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            models: vec![ModelConfig {
                name: "qwen".into(),
                kind: ModelKind::Primary,
                version: "1".into(),
                url: "http://example.test".into(),
                weight: 1.0,
            }],
        };
        base.validate().unwrap();

        let mut bad = base.clone();
        bad.models[0].weight = 0.0;
        assert!(bad.validate().is_err());

        let mut reserved = base;
        reserved.models[0].name = "consensus".into();
        assert!(reserved.validate().is_err());
    }
}
