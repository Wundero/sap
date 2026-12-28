//! Runs corpus recordings through the production multi-model pipeline.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use sap_domain::{Transcript, TranscriptStatus, Utterance};
use sap_processing::{
    AudioInput, ChunkedTranscriber, MultiModelTranscriber, PrimaryHttpTranscriber,
    SecondaryHttpTranscriber, TertiaryHttpTranscriber, TranscribeError, TranscribePolicy,
    Transcriber, rover_vote,
};
use serde::{Deserialize, Serialize};

use crate::capture::{Capture, CapturedTranscript, RecordingTranscriber, SystemResult};
use crate::manifest::Corpus;
use crate::normalize::same_language;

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
    /// Languages this model supports. Omit when unknown or unrestricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub languages: Option<Vec<String>>,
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
            if let Some(languages) = &model.languages {
                if languages.is_empty() {
                    return Err(RunConfigError::Invalid(format!(
                        "model {:?} languages must not be empty; omit the field to allow all",
                        model.name
                    )));
                }
                let mut seen = BTreeSet::new();
                for language in languages {
                    if language.trim().is_empty() {
                        return Err(RunConfigError::Invalid(format!(
                            "model {:?} has an empty supported language",
                            model.name
                        )));
                    }
                    if !seen.insert(language.to_ascii_lowercase()) {
                        return Err(RunConfigError::Invalid(format!(
                            "model {:?} repeats supported language {language:?}",
                            model.name
                        )));
                    }
                }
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
    /// Languages this model supports, when declared in the runner configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub languages: Option<Vec<String>>,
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
                languages: model.languages.clone(),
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
    let corpus = corpus.resolve_references(data_dir)?;

    let mut captured = Vec::new();
    let mut shared_models = Vec::new();
    let mut specs = Vec::new();
    for (spec, inner) in models {
        let capture = Capture::default();
        captured.push((spec.name.clone(), capture));
        let inner: Arc<dyn Transcriber> = Arc::from(inner);
        shared_models.push((spec.clone(), inner));
        specs.push(spec);
    }
    let consensus_capture = Capture::default();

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
        let item_languages = item_languages(item);
        let language = (item_languages.len() == 1).then(|| item_languages[0].clone());
        let policy = TranscribePolicy {
            language,
            ..TranscribePolicy::default()
        };

        let mut weighted = Vec::new();
        for ((spec, inner), (_, capture)) in shared_models.iter().zip(&captured) {
            let guarded: Box<dyn Transcriber> = Box::new(LanguageGuard {
                inner: Box::new(SharedTranscriber(Arc::clone(inner))),
                languages: spec.languages.clone(),
                item_languages: item_languages.clone(),
            });
            weighted.push((
                Box::new(RecordingTranscriber::new(guarded, capture.clone()))
                    as Box<dyn Transcriber>,
                spec.weight,
            ));
        }
        let base: Box<dyn Transcriber> = if weighted.len() == 1 {
            weighted.remove(0).0
        } else {
            Box::new(MultiModelTranscriber::new(weighted))
        };
        let transcriber = RecordingTranscriber::new(
            Box::new(ChunkedTranscriber::new(base, window_ms)),
            consensus_capture.clone(),
        );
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

struct SharedTranscriber(Arc<dyn Transcriber>);

#[async_trait]
impl Transcriber for SharedTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        self.0.transcribe(audio, policy).await
    }

    async fn transcribe_tracked(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn sap_processing::StageStore>,
    ) -> Result<Transcript, TranscribeError> {
        self.0.transcribe_tracked(audio, policy, stages).await
    }

    fn model_identity(&self) -> serde_json::Value {
        self.0.model_identity()
    }

    fn supports_source(&self) -> bool {
        self.0.supports_source()
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        self.0.transcribe_source(url, policy).await
    }
}

struct LanguageGuard {
    inner: Box<dyn Transcriber>,
    languages: Option<Vec<String>>,
    item_languages: Vec<String>,
}

#[async_trait]
impl Transcriber for LanguageGuard {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        if let Some(languages) = &self.languages {
            for language in self.item_languages.iter().chain(policy.language.iter()) {
                if !languages
                    .iter()
                    .any(|supported| same_language(supported, language))
                {
                    return Err(TranscribeError(format!("unsupported language {language}")));
                }
            }
        }
        self.inner.transcribe(audio, policy).await
    }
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
    let replacements: BTreeMap<&str, &ModelConfig> = config
        .models
        .iter()
        .map(|model| (model.name.as_str(), model))
        .collect();
    let mut rescored = run.clone();
    for spec in &mut rescored.models {
        let replacement = replacements[spec.name.as_str()];
        spec.weight = replacement.weight;
        spec.languages = replacement.languages.clone();
    }

    let item_ids: BTreeSet<String> = run
        .systems
        .values()
        .flat_map(|items| items.keys().cloned())
        .collect();
    let mut consensus_results = BTreeMap::new();
    for item_id in item_ids {
        let mut chunks_by_index: BTreeMap<usize, Vec<(Transcript, f32)>> = BTreeMap::new();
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
                    .push((transcript_from_chunk(chunk), spec.weight));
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
            let mut language = None;
            let mut failure = None;
            for hypotheses in chunks_by_index.into_values() {
                let mut voted = if hypotheses.len() == 1 {
                    hypotheses.into_iter().next().expect("single hypothesis").0
                } else {
                    match rover_vote(hypotheses) {
                        Ok(transcript) => transcript,
                        Err(error) => {
                            failure = Some(error.to_string());
                            break;
                        }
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

fn transcript_from_chunk(chunk: &CapturedTranscript) -> Transcript {
    let start_ms = chunk.words.first().map_or(0, |word| word.start_ms);
    let end_ms = chunk.words.last().map_or(0, |word| word.end_ms);
    let utterances = if chunk.words.is_empty() && chunk.text.trim().is_empty() {
        Vec::new()
    } else {
        vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms,
            end_ms,
            text: chunk.text.clone(),
            speaker: None,
            words: chunk.words.clone(),
        }]
    };
    Transcript {
        status: TranscriptStatus::Final,
        language: chunk.language.clone(),
        utterances,
    }
}

fn item_languages(item: &crate::manifest::Item) -> Vec<String> {
    item.reference
        .segments
        .iter()
        .map(|segment| segment.language.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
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
        "webm" => "audio/webm",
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
    /// The corpus manifest or a fetched reference file is invalid.
    #[error(transparent)]
    Manifest(#[from] crate::manifest::ManifestError),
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
        Access, AudioSource, Item, License, Origin, Reference, ReferenceKind, Segment, Split, Tags,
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
                    id: uuid::Uuid::new_v4(),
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
                }],
            })
        }
    }

    fn corpus() -> Corpus {
        Corpus {
            schema: 1,
            version: "v1".into(),
            sources: BTreeMap::new(),
            items: vec![Item {
                id: "one".into(),
                domain: "misc".into(),
                session: "s1".into(),
                split: Split::Test,
                access: Access::Restricted,
                origin: Origin::Natural,
                source_id: None,
                allowed_uses: None,
                speaker_count: None,
                tags: Tags::default(),
                audio: AudioSource {
                    path: "one.wav".into(),
                    url: None,
                    sha256: "a".repeat(64),
                    variants: BTreeMap::new(),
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
                        speaker: None,
                        start_ms: None,
                        end_ms: None,
                        words: None,
                    }],
                    file: None,
                },
            }],
            coverage: None,
            subsets: BTreeMap::new(),
        }
    }

    fn spec(name: &str, weight: f32) -> ModelSpec {
        ModelSpec {
            name: name.into(),
            kind: ModelKind::Secondary,
            version: "test-1".into(),
            url: "http://example.test".into(),
            weight,
            languages: None,
        }
    }

    fn model_config(name: &str, weight: f32) -> ModelConfig {
        ModelConfig {
            name: name.into(),
            kind: ModelKind::Secondary,
            version: "test-1".into(),
            url: "http://example.test".into(),
            weight,
            languages: None,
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
        for _ in 0..32_000 {
            writer.write_sample(0_i16).unwrap();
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
            models: vec![
                ModelConfig {
                    languages: Some(vec!["en".into()]),
                    ..model_config("first", 1.0)
                },
                model_config("second", 2.0),
            ],
        };
        let rescored = rescore_with_config(&loaded, &config).unwrap();
        assert_eq!(
            rescored.systems["consensus"]["one"].transcript.as_deref(),
            Some("world world")
        );
        assert_eq!(rescored.models[1].weight, 2.0);
        assert_eq!(rescored.models[0].languages, Some(vec!["en".into()]));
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

    #[tokio::test]
    async fn model_unsupported_language_is_not_called_or_voted() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("one.wav");
        write_audio(&path);
        let mut corpus = corpus();
        corpus.items[0].reference.segments[0].language = "zh".into();
        corpus.items[0].reference.segments[0].text = "你好".into();
        let mut english_only = spec("english_only", 1.0);
        english_only.languages = Some(vec!["en".into()]);
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![
            (
                english_only,
                Box::new(Fixed {
                    text: "hello".into(),
                    fail: false,
                }),
            ),
            (
                spec("multilingual", 1.0),
                Box::new(Fixed {
                    text: "ni hao".into(),
                    fail: false,
                }),
            ),
        ];
        let record = run_with_transcribers(
            &corpus,
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
        )
        .await
        .unwrap();
        let unsupported = &record.systems["english_only"]["one"];
        assert!(!unsupported.is_usable());
        assert!(
            unsupported
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("unsupported language zh")
        );
        assert_eq!(
            record.systems["consensus"]["one"].transcript.as_deref(),
            Some("ni hao ni hao")
        );
    }

    #[tokio::test]
    async fn model_unsupported_language_in_mixed_item_is_not_called_or_voted() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("one.wav");
        write_audio(&path);
        let mut corpus = corpus();
        corpus.items[0].reference.segments = vec![
            crate::manifest::Segment {
                language: "en".into(),
                text: "hello".into(),
                speaker: None,
                start_ms: None,
                end_ms: None,
                words: None,
            },
            crate::manifest::Segment {
                language: "zh".into(),
                text: "你好".into(),
                speaker: None,
                start_ms: None,
                end_ms: None,
                words: None,
            },
        ];
        let mut english_only = spec("english_only", 1.0);
        english_only.languages = Some(vec!["en".into()]);
        let mut chinese_only = spec("chinese_only", 1.0);
        chinese_only.languages = Some(vec!["zh".into()]);
        let models: Vec<(ModelSpec, Box<dyn Transcriber>)> = vec![
            (
                english_only,
                Box::new(Fixed {
                    text: "hello".into(),
                    fail: false,
                }),
            ),
            (
                chinese_only,
                Box::new(Fixed {
                    text: "ni hao".into(),
                    fail: false,
                }),
            ),
            (
                spec("multilingual", 1.0),
                Box::new(Fixed {
                    text: "hello ni hao".into(),
                    fail: false,
                }),
            ),
        ];
        let record = run_with_transcribers(
            &corpus,
            directory.path(),
            1_000,
            serde_json::Value::Null,
            models,
        )
        .await
        .unwrap();
        for (name, missing) in [("english_only", "zh"), ("chinese_only", "en")] {
            let unsupported = &record.systems[name]["one"];
            assert!(!unsupported.is_usable());
            assert!(
                unsupported
                    .error
                    .as_deref()
                    .unwrap_or_default()
                    .contains(&format!("unsupported language {missing}"))
            );
        }
        assert_eq!(
            record.systems["consensus"]["one"].transcript.as_deref(),
            Some("hello ni hao hello ni hao")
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
                languages: None,
            }],
        };
        base.validate().unwrap();

        let mut bad = base.clone();
        bad.models[0].weight = 0.0;
        assert!(bad.validate().is_err());

        let mut reserved = base.clone();
        reserved.models[0].name = "consensus".into();
        assert!(reserved.validate().is_err());
        let mut empty_languages = base;
        empty_languages.models[0].languages = Some(Vec::new());
        assert!(empty_languages.validate().is_err());
    }
}
