//! Shared speech processing operations used by live and asynchronous callers.

mod correction;
pub mod diarization;
pub mod echo;
pub mod filler;
pub mod find_replace;
pub mod keyterms;
pub mod model_assets;
mod modes;
pub mod name_replace;
pub mod postprocess;
mod provenance;
pub mod qa;
pub mod rewrite;
mod rover;
pub mod text;

pub use correction::diff_fast_vs_accurate;
pub use echo::{EchoConfig, EchoReport, mark_echo_utterances};
pub use filler::{CROSS_LINGUAL_DEFAULT, FillerDeletion, filler_words, remove_fillers};
pub use find_replace::{apply_find_replace, process_text};
pub use keyterms::{annotate_keyterms, detect_keyterm_matches, expand_keyterms};
pub use model_assets::prepare_model_assets;
pub use modes::{MergedRequest, ModeBundle, merge, resolve_policy};
pub use name_replace::{ResolvedSpeaker, replace_names_in_transcript, replace_names_in_utterances};
pub use postprocess::{
    postprocess_transcript, postprocess_with, postprocess_with_filler, process_utterance,
};
pub use provenance::{ModelInfo, ensure_model_provenance, merge_model_provenance};
pub use rewrite::{TextEdit, apply_text_edits, apply_utterance_edits, remap_offset};
pub use rover::{
    PARAKEET_LANGUAGES, QWEN3_LANGUAGES, WHISPER_LANGUAGES, WeightedHypothesis, rover_vote,
    rover_vote_hypotheses, rover_vote_hypotheses_with_threshold,
};

use crate::qa::DEFAULT_QA_FLAG_THRESHOLD;
use rover::{language_supported, normalize_language};

mod benchmark;
mod compliance;
mod pipeline;
mod registry;
mod speaker_match;
mod stages;
mod weights;

pub use benchmark::{BenchmarkReport, BenchmarkSample, benchmark_transcriber, report_row};
pub use compliance::{
    ComplianceData, ComplianceDeclaration, ComplianceError, ComplianceInput, ComplianceLevel,
    ComplianceRequest, ComplianceRequirements, ComplianceResolution, DeploymentCompliance,
    ModelCompliance,
};
pub use pipeline::{
    AsrSlotSpec, BuiltPipeline, BuiltShadowSlot, DiarizationSpec, PipelineSpec, SubstageSpec,
    ValidatedAsrSlot, ValidatedDiarization, ValidatedPipeline, ValidatedSubstage,
    prepare_pipeline_weights, selected_for_share,
};
pub use registry::{
    BackendKind, Capabilities, CommercialUse, CompliancePolicy, MANIFEST_SCHEMA, ModelBinding,
    ModelError, ModelLicense, ModelManifest, ModelRegistry, SidecarProtocol, StageKind,
    WeightArtifact,
};
pub use stages::{
    AsrStage, BackendFactory, BackendOptions, BackendRegistry, BoundAsr, BoundDiarizer,
    ClusteringStage, DiarizationPipeline, DiarizationStage, FaultIsolatedTranscriber,
    SegmentationStage, SidecarBackendFactory, SpeakerEmbeddingStage, SpeechSegment, StageIdentity,
};
pub use weights::{ModelCache, S3WeightConfig, S3WeightSource, WeightSource};

pub use speaker_match::{
    DEFAULT_MATCH_THRESHOLD, MAX_EMBED_CLIP_SECONDS, SpeakerCandidate, cosine_similarity,
    match_speaker_embeddings, match_speakers,
};

pub mod streaming;

pub use streaming::{
    LIVE_LATENCY_CEILING_MS, LIVE_LATENCY_TARGET_MS, LiveModelRouter, ModelSelection, ModelTier,
    StreamEvent, StreamingLatencyReport, StreamingModelConfig, StreamingSession,
    WebSocketStreamingSession, measure_streaming_latency,
};

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Cursor;

use async_trait::async_trait;
use sap_audio::{io::AudioData, vad::VadDetector};
use sap_domain::{
    ContestedSpan, FindReplaceEntry, KeytermEntry, MAX_CHANNEL_SPEAKERS, ModelProvenance,
    ModelPurpose, ModelStatus, Speaker, Transcript, TranscriptStatus, Utterance, Word,
    validate_find_replace, validate_keyterms, validate_prompt, validate_speaker_ids,
    validate_speaker_labels,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Per-channel speaker settings that override top-level policy for one channel.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChannelSpeakers {
    /// Optional lower bound on distinct speakers for this channel.
    #[serde(default)]
    pub min_speakers: Option<u32>,
    /// Optional upper bound on distinct speakers for this channel.
    #[serde(default)]
    pub max_speakers: Option<u32>,
    /// Optional restriction to these speaker identities for this channel.
    #[serde(default)]
    pub speaker_ids: Option<Vec<String>>,
    /// Minimum cosine similarity for matching a speaker snippet, in `0.0..=1.0`.
    #[serde(default)]
    pub speaker_match_threshold: Option<f32>,
    /// Speaker external id to output-label overrides for this channel.
    #[serde(default)]
    pub speaker_labels: Option<HashMap<String, String>>,
    /// Whether spoken candidate names are rewritten to labels for this channel.
    #[serde(default)]
    pub replace_labels_in_transcript: Option<bool>,
}

/// Caller-selected processing options.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscribePolicy {
    /// Requested or expected language code.
    pub language: Option<String>,
    /// Optional lower bound on distinct speakers.
    pub min_speakers: Option<u32>,
    /// Optional upper bound on distinct speakers.
    pub max_speakers: Option<u32>,
    /// Session stream identifier for session-derived work.
    pub stream_id: Option<u16>,
    /// Session channel identifier for session-derived work.
    pub channel_index: Option<u16>,
    /// Optional restriction to these caller-owned speaker identities.
    #[serde(default)]
    pub speaker_ids: Vec<String>,
    /// Configured named external speaker source and the caller's user ids.
    #[serde(default)]
    pub speaker_source: Option<NamedSpeakerSource>,
    /// Minimum cosine similarity for matching a speaker snippet, in `0.0..=1.0`.
    pub speaker_match_threshold: Option<f32>,
    /// Speaker external id to output-label overrides.
    #[serde(default)]
    pub speaker_labels: Option<HashMap<String, String>>,
    /// Whether spoken candidate names are rewritten to their resolved labels.
    #[serde(default = "default_true")]
    pub replace_labels_in_transcript: bool,
    /// Per-channel speaker settings indexed by channel number.
    #[serde(default)]
    pub channel_speakers: Option<Vec<ChannelSpeakers>>,
    /// Whether untrusted client drafts may be supplied as final-pass hints.
    #[serde(default)]
    pub draft_hints: bool,
    /// Correct spellings that bias recognition, optionally grouped by alternate spellings.
    #[serde(default)]
    pub keyterms: Option<Vec<KeytermEntry>>,
    /// Short scene-setting description of the recording, passed to the primary model.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Find/replace post-processing rules applied to final transcript text.
    #[serde(default)]
    pub find_replace: Option<Vec<FindReplaceEntry>>,
    /// Premade mode name selecting a static prompt/keyterm/find-replace bundle.
    #[serde(default)]
    pub mode: Option<String>,
    /// Whether final transcript text removes filler words such as "um" and "uh".
    #[serde(default)]
    pub filter_filler_words: bool,
    /// Bounded untrusted hints assembled by the worker; never authoritative text.
    #[serde(default, skip_deserializing)]
    pub hints: Vec<String>,
    /// Agreement threshold below which consensus utterances are flagged for review.
    #[serde(default)]
    pub qa_flag_threshold: Option<f64>,
    /// Effective compliance constraints for this request, resolved by the API.
    #[serde(default)]
    pub compliance: Option<ComplianceRequirements>,
}

/// Maximum number of speaker or user identifiers accepted in one request.
pub const MAX_SPEAKER_IDS: usize = 100;
/// Request selection of a configured named speaker source.
///
/// Only the configured source name and caller-owned user identifiers are accepted;
/// URLs, connection strings and table/column names belong to administrator
/// configuration, never to job policies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedSpeakerSource {
    /// Name of a configured speaker source allowed for the calling app.
    #[serde(alias = "source")]
    pub name: String,
    /// Caller-owned user identifiers to fetch snippets for.
    #[serde(default)]
    pub user_ids: Vec<String>,
}

const fn default_true() -> bool {
    true
}

impl Default for TranscribePolicy {
    fn default() -> Self {
        Self {
            language: None,
            min_speakers: None,
            max_speakers: None,
            stream_id: None,
            channel_index: None,
            speaker_ids: Vec::new(),
            speaker_source: None,
            speaker_match_threshold: None,
            speaker_labels: None,
            replace_labels_in_transcript: true,
            qa_flag_threshold: None,
            channel_speakers: None,
            draft_hints: false,
            keyterms: None,
            prompt: None,
            find_replace: None,
            mode: None,
            filter_filler_words: false,
            hints: Vec::new(),
            compliance: None,
        }
    }
}

impl TranscribePolicy {
    /// Validates prompt, keyterm, find/replace, and mode sizes without echoing patient data.
    ///
    /// # Errors
    ///
    /// Returns a generic validation message when a size limit is exceeded or a mode is unknown.
    pub fn validate(&self) -> Result<(), String> {
        validate_prompt(self.prompt.as_deref())?;
        if let Some(keyterms) = &self.keyterms {
            validate_keyterms(keyterms)?;
        }
        if let Some(threshold) = self.qa_flag_threshold
            && (!threshold.is_finite() || !(0.0..=1.0).contains(&threshold))
        {
            return Err("qa_flag_threshold must be between 0 and 1".into());
        }
        if let Some(find_replace) = &self.find_replace {
            validate_find_replace(find_replace)?;
        }
        self.validate_speaker_settings()?;
        modes::validate_mode(self.mode.as_deref())?;
        if self.mode.is_some() {
            let resolved = self.resolved();
            validate_prompt(resolved.prompt.as_deref())?;
            if let Some(keyterms) = &resolved.keyterms {
                validate_keyterms(keyterms)?;
            }
            if let Some(find_replace) = &resolved.find_replace {
                validate_find_replace(find_replace)?;
            }
        }
        Ok(())
    }

    fn validate_speaker_settings(&self) -> Result<(), String> {
        validate_speaker_ids(&self.speaker_ids)?;
        if let Some(labels) = &self.speaker_labels {
            validate_speaker_labels(labels)?;
        }
        validate_speaker_threshold(self.speaker_match_threshold, None)?;
        if let Some(channels) = &self.channel_speakers {
            if channels.len() > MAX_CHANNEL_SPEAKERS {
                return Err(format!(
                    "channel_speakers must contain at most {MAX_CHANNEL_SPEAKERS} entries"
                ));
            }
            for (index, channel) in channels.iter().enumerate() {
                if let Some(ids) = &channel.speaker_ids {
                    validate_speaker_ids(ids)
                        .map_err(|error| format!("channel_speakers[{index}]: {error}"))?;
                }
                if let Some(labels) = &channel.speaker_labels {
                    validate_speaker_labels(labels)
                        .map_err(|error| format!("channel_speakers[{index}]: {error}"))?;
                }
                validate_speaker_threshold(channel.speaker_match_threshold, Some(index))?;
            }
        }
        Ok(())
    }

    /// Returns an effective policy with the mode bundle merged into the request fields.
    #[must_use]
    pub fn resolved(&self) -> Self {
        modes::resolve_policy(self)
    }

    /// Returns an effective policy with this channel's speaker settings applied.
    ///
    /// Fields present in the matching `channel_speakers` entry override the
    /// top-level settings; absent fields fall back to the request settings.
    #[must_use]
    pub fn for_channel(&self) -> Self {
        let Some(entry) = self.channel_index.and_then(|index| {
            self.channel_speakers
                .as_ref()
                .and_then(|list| list.get(usize::from(index)))
        }) else {
            return self.clone();
        };
        let mut policy = self.clone();
        if entry.min_speakers.is_some() {
            policy.min_speakers = entry.min_speakers;
        }
        if entry.max_speakers.is_some() {
            policy.max_speakers = entry.max_speakers;
        }
        if let Some(speaker_ids) = &entry.speaker_ids {
            policy.speaker_ids = speaker_ids.clone();
        }
        if entry.speaker_match_threshold.is_some() {
            policy.speaker_match_threshold = entry.speaker_match_threshold;
        }
        if let Some(speaker_labels) = &entry.speaker_labels {
            policy.speaker_labels = Some(speaker_labels.clone());
        }
        if let Some(replace) = entry.replace_labels_in_transcript {
            policy.replace_labels_in_transcript = replace;
        }
        policy
    }

    /// Whether this policy requests keyterm biasing.
    #[must_use]
    pub fn has_keyterms(&self) -> bool {
        self.keyterms
            .as_ref()
            .is_some_and(|terms| !terms.is_empty())
    }
    /// Whether this policy supplies a non-empty prompt.
    #[must_use]
    pub fn has_prompt(&self) -> bool {
        self.prompt
            .as_deref()
            .is_some_and(|prompt| !prompt.trim().is_empty())
    }
}
fn validate_speaker_threshold(
    threshold: Option<f32>,
    channel: Option<usize>,
) -> Result<(), String> {
    let Some(threshold) = threshold else {
        return Ok(());
    };
    if !(0.0..=1.0).contains(&threshold) {
        return Err(match channel {
            Some(index) => {
                format!(
                    "channel_speakers[{index}]: speaker_match_threshold must be between 0 and 1"
                )
            }
            None => "speaker_match_threshold must be between 0 and 1".into(),
        });
    }
    Ok(())
}

/// Validates a raw JSON processing policy from an API request.
///
/// Unknown policy fields remain allowed for queue, priority, and future options.
/// Deserialization failures are deliberately generic so malformed keyterms or
/// prompts are never echoed into errors or logs.
///
/// # Errors
///
/// Returns a generic validation message for an invalid policy or exceeded limit.
pub fn validate_policy_json(policy: &serde_json::Value) -> Result<(), String> {
    if policy.is_null() {
        return Ok(());
    }
    if !policy.is_object() {
        return Err("processing policy must be an object".into());
    }
    let mut processing = policy.clone();
    if let Some(object) = processing.as_object_mut() {
        object.remove("compliance");
    }
    let parsed: TranscribePolicy =
        serde_json::from_value(processing).map_err(|_| "invalid processing policy".to_owned())?;
    parsed.validate()
}
fn unsupported_biasing_warnings(model: &str, policy: &TranscribePolicy) -> Vec<String> {
    let mut warnings = Vec::new();
    if policy.has_keyterms() {
        warnings.push(format!(
            "{model} does not support keyterm biasing; keyterms ignored"
        ));
    }
    if policy.has_prompt() {
        warnings.push(format!("{model} does not support prompts; prompt ignored"));
    }
    warnings
}
fn push_unique(target: &mut Vec<String>, values: impl IntoIterator<Item = String>) {
    for value in values {
        if !target.contains(&value) {
            target.push(value);
        }
    }
}

/// Durable storage for intermediate processing stage results.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait StageStore: Send + Sync {
    /// Loads a saved result for a stage when the model identity matches.
    async fn load_stage(
        &self,
        stage: &str,
        stage_index: i64,
        models: &Value,
    ) -> Result<Option<Value>, TranscribeError>;

    /// Saves a stage result while the caller still owns its work lease.
    async fn save_stage(
        &self,
        stage: &str,
        stage_index: i64,
        models: &Value,
        result: &Value,
    ) -> Result<(), TranscribeError>;
}

/// Audio input for a processing operation.
#[derive(Clone, Copy)]
pub struct AudioInput<'a> {
    /// Encoded audio bytes.
    pub bytes: &'a [u8],
    /// Media type of the encoded bytes.
    pub media_type: &'a str,
}

/// A transcript plus reusable speaker embeddings computed during diarization.
#[derive(Debug, Clone)]
pub struct TranscriptionOutput {
    /// Final transcript with speaker labels.
    pub transcript: Transcript,
    /// Per-speaker embeddings from the diarization backend, when available.
    pub speaker_embeddings: Vec<diarization::SpeakerEmbedding>,
    /// Model identifier of `speaker_embeddings`, when available.
    pub embedding_model_id: Option<String>,
}

/// A speech recognition implementation.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait Transcriber: Send + Sync {
    /// Produces a final transcript for the supplied audio.
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError>;

    /// Produces a transcript while persisting resumable intermediate stage results.
    async fn transcribe_tracked(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<Transcript, TranscribeError> {
        let _ = stages;
        self.transcribe(audio, policy).await
    }

    /// Produces a transcript plus reusable diarization speaker embeddings.
    async fn transcribe_output(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<TranscriptionOutput, TranscribeError> {
        Ok(TranscriptionOutput {
            transcript: self.transcribe_tracked(audio, policy, stages).await?,
            speaker_embeddings: Vec::new(),
            embedding_model_id: None,
        })
    }

    /// Stable identity of the model configuration that produces results.
    fn model_identity(&self) -> Value {
        json!({"kind": std::any::type_name::<Self>()})
    }

    /// Whether this implementation can fetch audio directly from a storage URL.
    fn supports_source(&self) -> bool {
        false
    }

    /// Identifies the ASR model or models this implementation invokes.
    fn models(&self) -> Vec<ModelInfo> {
        vec![ModelInfo::unknown()]
    }

    /// Lowercase language codes this model supports, or `None` when unrestricted.
    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        None
    }

    /// Transcribes audio fetched directly from a storage URL.
    async fn transcribe_source(
        &self,
        _url: &str,
        _policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        Err(TranscribeError::new(
            "transcriber does not support storage sources",
        ))
    }

    /// Whether this implementation owns a stateful streaming live session.
    fn supports_streaming(&self) -> bool {
        false
    }

    /// Opens an independent streaming live session for one stream/channel.
    ///
    /// # Errors
    ///
    /// Returns an error when streaming is unsupported or the model is unreachable.
    async fn open_stream(
        &self,
        _language: Option<&str>,
    ) -> Result<Box<dyn StreamingSession>, TranscribeError> {
        Err(TranscribeError::new(
            "transcriber does not support live streaming",
        ))
    }
}

/// Splits audio into bounded windows and invokes a transcriber per window.
///
/// This keeps model request bodies bounded and reuses the existing model APIs.
pub struct ChunkedTranscriber {
    inner: Box<dyn Transcriber>,
    window_ms: u64,
}

impl ChunkedTranscriber {
    /// Wraps `inner` and enforces windows of at most `window_ms` milliseconds.
    #[must_use]
    pub fn new(inner: Box<dyn Transcriber>, window_ms: u64) -> Self {
        Self {
            inner,
            window_ms: window_ms.max(1000),
        }
    }

    async fn process(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<Transcript, TranscribeError> {
        let window_samples = usize::try_from(self.window_ms * 16)
            .unwrap_or(usize::MAX)
            .max(1);
        let models = json!({"asr": self.model_identity()});
        let mut decoder = StreamingAudioDecoder::new()?;
        let mut pending = Vec::<i16>::new();
        let mut utterances = Vec::new();
        let mut language = None;
        let mut provenance = Vec::new();
        let mut warnings = Vec::new();
        let mut offset_ms = 0_u64;
        let mut window_index = 0_i64;
        for chunk in audio.bytes.chunks(64 * 1024) {
            decoder.push(chunk).await?;
            pending.extend(decoder.drain(std::time::Duration::from_millis(2)).await?);
            while pending.len() >= window_samples {
                let take = silence_aware_window_end(&pending, window_samples);
                let window: Vec<i16> = pending.drain(..take).collect();
                transcribe_window(
                    self.inner.as_ref(),
                    &window,
                    policy,
                    offset_ms,
                    window_index,
                    stages,
                    &models,
                    &mut utterances,
                    &mut language,
                    &mut provenance,
                    &mut warnings,
                )
                .await?;
                window_index += 1;
                offset_ms += u64::try_from(window.len() * 1000 / 16_000).unwrap_or(0);
            }
        }
        pending.extend(decoder.finish().await?);
        while !pending.is_empty() {
            let take = if pending.len() > window_samples {
                silence_aware_window_end(&pending, window_samples)
            } else {
                pending.len()
            };
            let window: Vec<i16> = pending.drain(..take).collect();
            transcribe_window(
                self.inner.as_ref(),
                &window,
                policy,
                offset_ms,
                window_index,
                stages,
                &models,
                &mut utterances,
                &mut language,
                &mut provenance,
                &mut warnings,
            )
            .await?;
            window_index += 1;
            offset_ms += u64::try_from(window.len() * 1000 / 16_000).unwrap_or(0);
        }
        let mut transcript = Transcript {
            status: TranscriptStatus::Final,
            language,
            utterances,
            model_provenance: provenance,
            skipped_speaker_ids: Vec::new(),
            warnings,
            languages: Vec::new(),
        };
        if transcript.model_provenance.is_empty() {
            let skipped = self.inner.models().into_iter().map(|model| {
                model.provenance(
                    ModelPurpose::Asr,
                    ModelStatus::Skipped,
                    Some("no audio windows".into()),
                )
            });
            merge_model_provenance(&mut transcript.model_provenance, skipped);
        } else {
            ensure_model_provenance(&mut transcript, &self.inner.models(), ModelPurpose::Asr);
        }
        Ok(transcript)
    }
}

#[async_trait]
impl Transcriber for ChunkedTranscriber {
    #[tracing::instrument(skip_all, level = "debug", fields(bytes = audio.bytes.len(), window_ms = self.window_ms))]
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        self.process(audio, policy, None).await
    }

    async fn transcribe_tracked(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<Transcript, TranscribeError> {
        self.process(audio, policy, stages).await
    }

    fn model_identity(&self) -> Value {
        json!({
            "kind": "chunked",
            "inner": self.inner.model_identity(),
            "window_ms": self.window_ms,
        })
    }

    fn models(&self) -> Vec<ModelInfo> {
        self.inner.models()
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.inner.supported_languages()
    }

    fn supports_source(&self) -> bool {
        self.inner.supports_source()
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        let mut transcript = self.inner.transcribe_source(url, policy).await?;
        ensure_model_provenance(&mut transcript, &self.inner.models(), ModelPurpose::Asr);
        Ok(transcript)
    }
}

#[allow(clippy::too_many_arguments)]
async fn transcribe_window(
    inner: &dyn Transcriber,
    pcm: &[i16],
    policy: &TranscribePolicy,
    offset_ms: u64,
    window_index: i64,
    stages: Option<&dyn StageStore>,
    models: &Value,
    utterances: &mut Vec<Utterance>,
    language: &mut Option<String>,
    provenance: &mut Vec<sap_domain::ModelProvenance>,
    warnings: &mut Vec<String>,
) -> Result<(), TranscribeError> {
    if pcm.is_empty() || !window_has_speech(pcm) {
        return Ok(());
    }
    let mut part =
        if let Some(stages) = stages {
            match stages
                .load_stage("asr_window", window_index, models)
                .await?
            {
                Some(value) => Some(serde_json::from_value::<Transcript>(value).map_err(
                    |error| TranscribeError(format!("invalid saved ASR window result: {error}")),
                )?),
                None => None,
            }
        } else {
            None
        };
    if part.is_none() {
        let wav = pcm16k_to_wav(pcm)?;
        let mut fresh = inner
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                policy,
            )
            .await?;
        for utterance in &mut fresh.utterances {
            utterance.start_ms += offset_ms;
            utterance.end_ms += offset_ms;
            for word in &mut utterance.words {
                word.start_ms += offset_ms;
                word.end_ms += offset_ms;
            }
            for span in &mut utterance.contested_spans {
                span.start_ms += offset_ms;
                span.end_ms += offset_ms;
            }
        }
        if let Some(stages) = stages {
            let value = serde_json::to_value(&fresh).map_err(|error| {
                TranscribeError(format!("cannot encode ASR window result: {error}"))
            })?;
            stages
                .save_stage("asr_window", window_index, models, &value)
                .await?;
        }
        part = Some(fresh);
    }
    let Some(mut part) = part else {
        return Ok(());
    };
    ensure_model_provenance(&mut part, &inner.models(), ModelPurpose::Asr);
    merge_model_provenance(provenance, part.model_provenance);
    if language.is_none() {
        *language = part.language.take();
    }
    push_unique(warnings, part.warnings);
    utterances.extend(part.utterances);
    Ok(())
}

const MIN_CHUNK_SILENCE_SECONDS: f64 = 0.10;

fn detected_speech(pcm: &[i16]) -> Vec<sap_audio::vad::SpeechSegment> {
    let floats: Vec<f32> = pcm
        .iter()
        .map(|sample| f32::from(*sample) / 32768.0)
        .collect();
    VadDetector::new().detect_speech(&AudioData {
        sample_rate: 16_000,
        samples: floats,
        channels: 1,
    })
}

fn window_has_speech(pcm: &[i16]) -> bool {
    !detected_speech(pcm).is_empty()
}

fn silence_aware_window_end(samples: &[i16], window_samples: usize) -> usize {
    let length = samples.len().min(window_samples);
    if length == 0 {
        return 0;
    }
    let segments = detected_speech(&samples[..length]);
    if segments.is_empty() {
        return length;
    }
    let duration = length as f64 / 16_000.0;
    let mut gaps = Vec::new();
    let mut cursor = 0.0_f64;
    for segment in segments {
        let start = segment.start.clamp(cursor, duration);
        if start - cursor >= MIN_CHUNK_SILENCE_SECONDS {
            gaps.push((cursor, start));
        }
        cursor = cursor.max(segment.end.min(duration));
    }
    if duration - cursor >= MIN_CHUNK_SILENCE_SECONDS {
        gaps.push((cursor, duration));
    }
    let min_cut = duration * 0.25;
    gaps.into_iter()
        .rev()
        .find(|(_, end)| *end > min_cut)
        .map_or(length, |(start, end)| {
            let midpoint = ((start + end) / 2.0).max(min_cut);
            ((midpoint * 16_000.0).round() as usize).clamp(1, length)
        })
}

/// Runs several transcribers concurrently and merges successes with ROVER voting.
pub struct MultiModelTranscriber {
    models: Vec<(Box<dyn Transcriber>, f32)>,
    qa_flag_threshold: f64,
}

impl MultiModelTranscriber {
    /// Creates a multi-model transcriber with model voting weights.
    #[must_use]
    pub fn new(models: Vec<(Box<dyn Transcriber>, f32)>) -> Self {
        Self {
            models,
            qa_flag_threshold: DEFAULT_QA_FLAG_THRESHOLD,
        }
    }

    /// Sets the default review threshold used when a request does not override it.
    #[must_use]
    pub fn with_qa_flag_threshold(mut self, threshold: f64) -> Self {
        self.qa_flag_threshold = threshold;
        self
    }

    fn qa_flag_threshold(&self, policy: &TranscribePolicy) -> Result<f64, TranscribeError> {
        let threshold = policy.qa_flag_threshold.unwrap_or(self.qa_flag_threshold);
        if !threshold.is_finite() || !(0.0..=1.0).contains(&threshold) {
            return Err(TranscribeError::new(
                "qa_flag_threshold must be between 0 and 1",
            ));
        }
        Ok(threshold)
    }

    fn eligible_models<'a>(
        &'a self,
        policy: &TranscribePolicy,
        errors: &mut Vec<String>,
        failures: &mut Vec<ModelProvenance>,
    ) -> Vec<&'a (Box<dyn Transcriber>, f32)> {
        let requested = policy.language.as_deref().and_then(normalize_language);
        let mut active = Vec::with_capacity(self.models.len());
        for entry in &self.models {
            let (model, _) = entry;
            if let Some(language) = requested.as_deref()
                && let Some(supported) = model.supported_languages()
                && !language_supported(supported, language)
            {
                let reason = format!("model does not support language {language}");
                errors.push(reason.clone());
                failures.extend(model.models().into_iter().map(|info| {
                    info.provenance(
                        ModelPurpose::Asr,
                        ModelStatus::Skipped,
                        Some(reason.clone()),
                    )
                }));
                continue;
            }
            active.push(entry);
        }
        active
    }

    fn collect_hypotheses(
        results: Vec<Result<Transcript, TranscribeError>>,
        active: &[&(Box<dyn Transcriber>, f32)],
        errors: &mut Vec<String>,
        failures: &mut Vec<ModelProvenance>,
    ) -> Vec<WeightedHypothesis> {
        let mut hypotheses = Vec::new();
        for (result, (model, weight)) in results.into_iter().zip(active) {
            match result {
                Ok(mut transcript) => {
                    ensure_model_provenance(&mut transcript, &model.models(), ModelPurpose::Asr);
                    hypotheses.push(WeightedHypothesis {
                        transcript,
                        weight: *weight,
                        supported_languages: model.supported_languages(),
                    });
                }
                Err(error) => {
                    let message = error.to_string();
                    errors.push(message.clone());
                    failures.extend(model.models().into_iter().map(|info| {
                        info.provenance(
                            ModelPurpose::Asr,
                            ModelStatus::Failed,
                            Some(message.clone()),
                        )
                    }));
                }
            }
        }
        hypotheses
    }
}

#[async_trait]
impl Transcriber for MultiModelTranscriber {
    #[tracing::instrument(skip_all, level = "debug", fields(models = self.models.len(), bytes = audio.bytes.len()))]
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        if self.models.is_empty() {
            return Err(TranscribeError::new("no ASR models are configured"));
        }
        let qa_flag_threshold = self.qa_flag_threshold(policy)?;
        let mut errors = Vec::new();
        let mut failures = Vec::new();
        let active = self.eligible_models(policy, &mut errors, &mut failures);
        if active.is_empty() {
            return Err(TranscribeError::new(format!(
                "no ASR model supports the requested language: {}",
                errors.join("; ")
            )));
        }
        let futures = active
            .iter()
            .map(|(model, _)| model.transcribe(audio, policy));
        let results = futures_util::future::join_all(futures).await;
        let hypotheses = Self::collect_hypotheses(results, &active, &mut errors, &mut failures);
        if hypotheses.is_empty() {
            return Err(TranscribeError::new(format!(
                "all ASR models failed: {}",
                errors.join("; ")
            )));
        }
        let mut warnings = Vec::new();
        for hypothesis in &hypotheses {
            push_unique(&mut warnings, hypothesis.transcript.warnings.clone());
        }
        let mut transcript = rover_vote_hypotheses_with_threshold(hypotheses, qa_flag_threshold)?;
        push_unique(&mut transcript.warnings, warnings);
        merge_model_provenance(&mut transcript.model_provenance, failures);
        Ok(transcript)
    }

    fn models(&self) -> Vec<ModelInfo> {
        self.models
            .iter()
            .flat_map(|(model, _)| model.models())
            .collect()
    }

    fn model_identity(&self) -> Value {
        json!({
            "kind": "multi_model",
            "models": self.models.iter().map(|(model, weight)| {
                json!({"model": model.model_identity(), "weight": weight})
            }).collect::<Vec<_>>(),
        })
    }

    fn supports_source(&self) -> bool {
        !self.models.is_empty() && self.models.iter().all(|(model, _)| model.supports_source())
    }

    #[tracing::instrument(skip_all, level = "debug", fields(models = self.models.len()))]
    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        if self.models.is_empty() {
            return Err(TranscribeError::new("no ASR models are configured"));
        }
        let qa_flag_threshold = self.qa_flag_threshold(policy)?;
        let mut errors = Vec::new();
        let mut failures = Vec::new();
        let active = self.eligible_models(policy, &mut errors, &mut failures);
        if active.is_empty() {
            return Err(TranscribeError::new(format!(
                "no ASR model supports the requested language: {}",
                errors.join("; ")
            )));
        }
        let futures = active
            .iter()
            .map(|(model, _)| model.transcribe_source(url, policy));
        let results = futures_util::future::join_all(futures).await;
        let hypotheses = Self::collect_hypotheses(results, &active, &mut errors, &mut failures);
        if hypotheses.is_empty() {
            return Err(TranscribeError::new(format!(
                "all source ASR models failed: {}",
                errors.join("; ")
            )));
        }
        let mut warnings = Vec::new();
        for hypothesis in &hypotheses {
            push_unique(&mut warnings, hypothesis.transcript.warnings.clone());
        }
        let mut transcript = rover_vote_hypotheses_with_threshold(hypotheses, qa_flag_threshold)?;
        push_unique(&mut transcript.warnings, warnings);
        merge_model_provenance(&mut transcript.model_provenance, failures);
        Ok(transcript)
    }
}

/// A transcription failure that a worker may retry.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct TranscribeError(pub String);

impl TranscribeError {
    /// Creates a model or stage transcription error.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// One speaker turn produced by diarization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiarizationTurn {
    /// Start offset in milliseconds.
    pub start_ms: u64,
    /// End offset in milliseconds.
    pub end_ms: u64,
    /// Speaker identifier within this recording.
    pub speaker: String,
}

/// A speaker diarization implementation.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait Diarizer: Send + Sync {
    /// Returns speaker turns for the supplied audio.
    async fn diarize(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Vec<DiarizationTurn>, TranscribeError>;

    /// Returns speaker turns plus reusable speaker embeddings.
    async fn diarize_output(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<diarization::DiarizationOutput, TranscribeError> {
        Ok(diarization::DiarizationOutput {
            turns: self.diarize(audio, policy).await?,
            ..diarization::DiarizationOutput::default()
        })
    }

    /// Identifier of the embedding model produced by [`Self::diarize_output`].
    fn embedding_model_id(&self) -> Option<&str> {
        None
    }

    /// Identifies the diarization model this implementation invokes.
    fn model(&self) -> ModelInfo {
        ModelInfo::unknown()
    }

    /// Stable identity of the diarization model configuration.
    fn model_identity(&self) -> Value {
        json!({"kind": std::any::type_name::<Self>()})
    }
}

fn apply_bearer(request: reqwest::RequestBuilder, token: Option<&str>) -> reqwest::RequestBuilder {
    match token {
        Some(token) => request.bearer_auth(token),
        None => request,
    }
}

/// HTTP client for the existing sherpa-onnx diarization service.
pub struct HttpDiarizer {
    client: reqwest::Client,
    base_url: String,
    token: Option<String>,
    model: ModelInfo,
}

impl HttpDiarizer {
    /// Creates a client targeting `/diarize`.
    #[must_use]
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            token: None,
            model: ModelInfo::new("pyannote-segmentation", "3.0"),
        }
    }

    /// Sends `Authorization: Bearer <token>` on requests to the service.
    #[must_use]
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Overrides the model name and version recorded in transcript provenance.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>, version: impl Into<String>) -> Self {
        self.model = ModelInfo::new(model, version);
        self
    }

    /// Attaches an optional model manifest identifier to transcript provenance.
    #[must_use]
    pub fn with_manifest_id(mut self, manifest_id: impl Into<String>) -> Self {
        self.model = self.model.with_manifest_id(manifest_id);
        self
    }
}

#[derive(Deserialize)]
struct DiarizeResponse {
    turns: Vec<DiarizeTurnResponse>,
}

#[derive(Deserialize)]
struct DiarizeTurnResponse {
    start: f64,
    end: f64,
    speaker: String,
}

#[async_trait]
impl Diarizer for HttpDiarizer {
    #[tracing::instrument(skip_all, level = "debug", fields(bytes = audio.bytes.len(), min_speakers = ?policy.min_speakers, max_speakers = ?policy.max_speakers))]
    async fn diarize(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Vec<DiarizationTurn>, TranscribeError> {
        let wav = decode_to_wav(audio.bytes, audio.media_type).await?;
        let mut request = apply_bearer(
            self.client
                .post(format!("{}/diarize", self.base_url))
                .body(wav.into_owned()),
            self.token.as_deref(),
        );
        if let Some(min) = policy.min_speakers {
            request = request.header("X-Min-Speakers", min.to_string());
        }
        if let Some(max) = policy.max_speakers {
            request = request.header("X-Max-Speakers", max.to_string());
        }
        let response = request.send().await.map_err(|error| {
            TranscribeError::new(format!("diarization request failed: {error}"))
        })?;
        if !response.status().is_success() {
            return Err(TranscribeError::new(format!(
                "diarization service returned {}",
                response.status()
            )));
        }
        let parsed: DiarizeResponse = response.json().await.map_err(|error| {
            TranscribeError::new(format!("invalid diarization response: {error}"))
        })?;
        Ok(parsed
            .turns
            .into_iter()
            .map(|turn| DiarizationTurn {
                start_ms: seconds_to_ms(turn.start),
                end_ms: seconds_to_ms(turn.end),
                speaker: turn.speaker,
            })
            .collect())
    }

    fn model(&self) -> ModelInfo {
        self.model.clone()
    }

    fn model_identity(&self) -> Value {
        json!({
            "kind": "diarization_http",
            "base_url": self.base_url,
            "model": self.model.model,
            "version": self.model.version,
            "manifest_id": &self.model.manifest_id,
        })
    }
}

/// Transcription followed by optional diarization and speaker assignment.
pub struct ProcessingPipeline {
    transcriber: Box<dyn Transcriber>,
    diarizer: Option<Box<dyn Diarizer>>,
}

impl ProcessingPipeline {
    /// Creates a pipeline with an optional diarization stage.
    #[must_use]
    pub fn new(transcriber: Box<dyn Transcriber>, diarizer: Option<Box<dyn Diarizer>>) -> Self {
        Self {
            transcriber,
            diarizer,
        }
    }

    async fn process(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<TranscriptionOutput, TranscribeError> {
        let wav = decode_to_wav(audio.bytes, audio.media_type).await?;
        let decoded = AudioInput {
            bytes: wav.as_ref(),
            media_type: "audio/wav",
        };
        let mut transcript = self
            .transcriber
            .transcribe_tracked(decoded, policy, stages)
            .await?;
        let mut speaker_embeddings = Vec::new();
        let mut embedding_model_id = None;
        ensure_model_provenance(
            &mut transcript,
            &self.transcriber.models(),
            ModelPurpose::Asr,
        );
        if let Some(diarizer) = &self.diarizer {
            let model = diarizer.model();
            let models = json!({"diarizer": diarizer.model_identity()});
            let output = if let Some(stages) = stages {
                match stages.load_stage("diarization", 0, &models).await? {
                    Some(value) if value.is_array() => {
                        let turns = serde_json::from_value::<Vec<DiarizationTurn>>(value).map_err(
                            |error| {
                                TranscribeError(format!(
                                    "invalid saved diarization result: {error}"
                                ))
                            },
                        )?;
                        diarization::DiarizationOutput {
                            turns,
                            ..diarization::DiarizationOutput::default()
                        }
                    }
                    Some(value) => serde_json::from_value::<diarization::DiarizationOutput>(value)
                        .map_err(|error| {
                            TranscribeError(format!("invalid saved diarization result: {error}"))
                        })?,
                    None => {
                        let output = diarizer.diarize_output(decoded, policy).await?;
                        let value = serde_json::to_value(&output).map_err(|error| {
                            TranscribeError(format!("cannot encode diarization result: {error}"))
                        })?;
                        stages.save_stage("diarization", 0, &models, &value).await?;
                        output
                    }
                }
            } else {
                diarizer.diarize_output(decoded, policy).await?
            };
            merge_model_provenance(
                &mut transcript.model_provenance,
                [model.provenance(ModelPurpose::Diarization, ModelStatus::Succeeded, None)],
            );
            assign_speakers(&mut transcript.utterances, &output.turns);
            speaker_embeddings = output.speaker_embeddings;
            embedding_model_id = diarizer.embedding_model_id().map(str::to_owned);
        }
        Ok(TranscriptionOutput {
            transcript,
            speaker_embeddings,
            embedding_model_id,
        })
    }
}

#[async_trait]
impl Transcriber for ProcessingPipeline {
    #[tracing::instrument(skip_all, level = "debug", fields(bytes = audio.bytes.len(), diarization = self.diarizer.is_some()))]
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        Ok(self.process(audio, policy, None).await?.transcript)
    }

    async fn transcribe_tracked(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<Transcript, TranscribeError> {
        Ok(self.process(audio, policy, stages).await?.transcript)
    }

    async fn transcribe_output(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<TranscriptionOutput, TranscribeError> {
        self.process(audio, policy, stages).await
    }

    fn model_identity(&self) -> Value {
        json!({
            "asr": self.transcriber.model_identity(),
            "diarizer": self.diarizer.as_ref().map(|diarizer| diarizer.model_identity()),
        })
    }

    fn models(&self) -> Vec<ModelInfo> {
        self.transcriber.models()
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.transcriber.supported_languages()
    }

    fn supports_source(&self) -> bool {
        self.diarizer.is_none() && self.transcriber.supports_source()
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        let mut transcript = self.transcriber.transcribe_source(url, policy).await?;
        ensure_model_provenance(
            &mut transcript,
            &self.transcriber.models(),
            ModelPurpose::Asr,
        );
        Ok(transcript)
    }
}

type SpeakerWordGroup = (Option<String>, Vec<(Word, Option<(usize, usize)>)>);

fn assign_speakers(utterances: &mut Vec<Utterance>, turns: &[DiarizationTurn]) {
    if turns.is_empty() {
        return;
    }
    let mut result = Vec::new();
    for mut utterance in utterances.drain(..) {
        let agreement_score = utterance.agreement_score;
        let flagged_for_review = utterance.flagged_for_review;
        let contested_spans = utterance.contested_spans.clone();
        if utterance.words.is_empty() {
            if let Some(speaker) = best_speaker(utterance.start_ms, utterance.end_ms, turns) {
                utterance.speaker = Some(Speaker {
                    id: speaker,
                    external_id: None,
                    name: None,
                });
            }
            result.push(utterance);
            continue;
        }
        let offsets = word_offsets(&utterance.text, &utterance.words);
        let mut groups: Vec<SpeakerWordGroup> = Vec::new();
        for (word, offset) in std::mem::take(&mut utterance.words)
            .into_iter()
            .zip(offsets)
        {
            let speaker = best_speaker(word.start_ms, word.end_ms, turns);
            match groups.last_mut() {
                Some((current, words)) if current == &speaker => words.push((word, offset)),
                _ => groups.push((speaker, vec![(word, offset)])),
            }
        }
        if groups.len() == 1 {
            let (speaker, words) = groups.pop().expect("one group");
            utterance.words = words.into_iter().map(|(word, _)| word).collect();
            utterance.speaker = speaker.map(|id| Speaker {
                id,
                external_id: None,
                name: None,
            });
            result.push(utterance);
            continue;
        }
        let aligned = groups
            .iter()
            .all(|(_, group)| group.iter().all(|(_, offset)| offset.is_some()));
        let mut previous_end = 0usize;
        let mut group_word_start = 0usize;
        for (index, (speaker, group)) in groups.into_iter().enumerate() {
            let group_len = group.len();
            let start_ms = group
                .first()
                .map_or(utterance.start_ms, |(word, _)| word.start_ms);
            let end_ms = group
                .last()
                .map_or(utterance.end_ms, |(word, _)| word.end_ms);
            let text = if aligned {
                let end = group
                    .last()
                    .and_then(|(_, offset)| offset.map(|(_, end)| end))
                    .unwrap_or(previous_end);
                let start = if index == 0 { 0 } else { previous_end };
                previous_end = end;
                utterance
                    .text
                    .get(start..end)
                    .map(str::to_owned)
                    .unwrap_or_else(|| group.iter().map(|(word, _)| word.text.as_str()).collect())
            } else {
                group.iter().map(|(word, _)| word.text.as_str()).collect()
            };
            let words: Vec<Word> = group.into_iter().map(|(word, _)| word).collect();
            let split_spans = remap_contested_spans(&contested_spans, group_word_start, &words);
            group_word_start += group_len;
            result.push(Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms,
                end_ms,
                text,
                speaker: speaker.map(|id| Speaker {
                    id,
                    external_id: None,
                    name: None,
                }),
                words,
                agreement_score,
                flagged_for_review,
                contested_spans: split_spans,
                keyterms: Vec::new(),
                echo: None,
                language: None,
                language_confidence: None,
                language_source: None,
            });
        }
    }
    *utterances = result;
}

fn remap_contested_spans(
    spans: &[ContestedSpan],
    original_start: usize,
    words: &[Word],
) -> Vec<ContestedSpan> {
    let Some(original_end) = original_start
        .checked_add(words.len())
        .and_then(|end| end.checked_sub(1))
    else {
        return Vec::new();
    };
    spans
        .iter()
        .filter_map(|span| {
            let start = span.start_word.max(original_start);
            let end = span.end_word.min(original_end);
            if start > end {
                return None;
            }
            let start_word = start - original_start;
            let end_word = end - original_start;
            let slice = &words[start_word..=end_word];
            let first = slice.first()?;
            let last = slice.last()?;
            let mut text = String::new();
            for word in slice {
                let trimmed = word.text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !text.is_empty() && !rover::joins_without_space(&text, trimmed, false) {
                    text.push(' ');
                }
                text.push_str(trimmed);
            }
            Some(ContestedSpan {
                start_word,
                end_word,
                start_ms: first.start_ms,
                end_ms: last.end_ms,
                text,
                margin: span.margin,
            })
        })
        .collect()
}

fn word_offsets(text: &str, words: &[Word]) -> Vec<Option<(usize, usize)>> {
    let mut cursor = 0usize;
    words
        .iter()
        .map(|word| {
            let trimmed = word.text.trim();
            if trimmed.is_empty() {
                return None;
            }
            let start = text[cursor..]
                .find(trimmed)
                .map(|relative| cursor + relative)?;
            let end = start + trimmed.len();
            cursor = end;
            Some((start, end))
        })
        .collect()
}

fn best_speaker(start_ms: u64, end_ms: u64, turns: &[DiarizationTurn]) -> Option<String> {
    let mut best: Option<(u64, &str)> = None;
    for turn in turns {
        let overlap_start = start_ms.max(turn.start_ms);
        let overlap_end = end_ms.max(start_ms).min(turn.end_ms);
        let overlap = overlap_end.saturating_sub(overlap_start);
        if overlap > 0 && best.is_none_or(|(current, _)| overlap > current) {
            best = Some((overlap, turn.speaker.as_str()));
        }
    }
    if best.is_none()
        && end_ms <= start_ms
        && let Some(turn) = turns
            .iter()
            .find(|turn| turn.start_ms <= start_ms && start_ms < turn.end_ms)
    {
        return Some(turn.speaker.clone());
    }
    best.map(|(_, speaker)| speaker.to_owned())
}

/// Computes a fixed-dimension speaker embedding from audio.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait Embedder: Send + Sync {
    /// Returns the embedding for the supplied audio.
    async fn embed(&self, audio: AudioInput<'_>) -> Result<Vec<f32>, TranscribeError>;

    /// Identifies the embedding model this implementation invokes.
    fn model(&self) -> ModelInfo {
        ModelInfo::unknown()
    }

    /// Identifier of the embedding model stored with speaker samples.
    fn model_id(&self) -> String {
        self.model().storage_id()
    }
}

/// HTTP client for a speaker embedding service exposing `POST /embed`.
pub struct HttpEmbedder {
    client: reqwest::Client,
    base_url: String,
    token: Option<String>,
    model: ModelInfo,
    model_id: Option<String>,
}

impl HttpEmbedder {
    /// Creates a client targeting `/embed`.
    #[must_use]
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            token: None,
            model: ModelInfo::new("3dspeaker-embedding", "eres2net-base"),
            model_id: None,
        }
    }

    /// Sends `Authorization: Bearer <token>` on requests to the service.
    #[must_use]
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Overrides the model name and version recorded in transcript provenance.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>, version: impl Into<String>) -> Self {
        self.model = ModelInfo::new(model, version);
        self
    }

    /// Attaches an optional model manifest identifier to transcript provenance.
    #[must_use]
    pub fn with_manifest_id(mut self, manifest_id: impl Into<String>) -> Self {
        self.model = self.model.with_manifest_id(manifest_id);
        self
    }

    /// Records the embedding model identifier stored with speaker samples.
    #[must_use]
    pub fn with_model_id(mut self, model_id: impl Into<String>) -> Self {
        self.model_id = Some(model_id.into());
        self
    }
}

#[derive(Deserialize)]
struct EmbedResponse {
    embedding: Vec<f32>,
}

#[async_trait]
impl Embedder for HttpEmbedder {
    #[tracing::instrument(skip_all, level = "debug", fields(bytes = audio.bytes.len(), media_type = audio.media_type))]
    async fn embed(&self, audio: AudioInput<'_>) -> Result<Vec<f32>, TranscribeError> {
        let response = apply_bearer(
            self.client
                .post(format!("{}/embed", self.base_url))
                .header("Content-Type", audio.media_type)
                .body(audio.bytes.to_vec()),
            self.token.as_deref(),
        )
        .send()
        .await
        .map_err(|error| TranscribeError::new(format!("embedding request failed: {error}")))?;
        if !response.status().is_success() {
            return Err(TranscribeError::new(format!(
                "embedding service returned {}",
                response.status()
            )));
        }
        let parsed: EmbedResponse = response.json().await.map_err(|error| {
            TranscribeError::new(format!("invalid embedding response: {error}"))
        })?;
        Ok(parsed.embedding)
    }

    fn model(&self) -> ModelInfo {
        self.model.clone()
    }

    fn model_id(&self) -> String {
        self.model_id
            .clone()
            .unwrap_or_else(|| self.model.storage_id())
    }
}

/// Decodes encoded audio to mono 16 kHz signed 16-bit WAV bytes.
///
/// Canonical 16 kHz mono PCM16 WAV input is returned borrowed without copying.
#[tracing::instrument(skip_all, level = "debug", fields(bytes = bytes.len(), media_type))]
pub async fn decode_to_wav<'a>(
    bytes: &'a [u8],
    media_type: &str,
) -> Result<Cow<'a, [u8]>, TranscribeError> {
    if is_canonical_wav_pcm16k(bytes) {
        return Ok(Cow::Borrowed(bytes));
    }
    Ok(Cow::Owned(pcm16k_to_wav(
        &decode_pcm16k(bytes, media_type).await?,
    )?))
}

/// Decodes encoded audio and returns its duration in milliseconds.
pub async fn audio_duration_ms(bytes: &[u8], media_type: &str) -> Result<u64, TranscribeError> {
    let samples = u64::try_from(decode_pcm16k(bytes, media_type).await?.len()).unwrap_or(0);
    Ok(samples * 1000 / 16_000)
}

async fn run_ffmpeg(bytes: &[u8], format: &str) -> Result<Vec<u8>, TranscribeError> {
    use std::process::Stdio;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::process::Command;

    let mut child = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            "pipe:0",
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "pcm_s16le",
            "-f",
            format,
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| TranscribeError::new(format!("cannot start ffmpeg: {error}")))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let input = bytes.to_vec();
    let writer = tokio::spawn(async move {
        let _ = stdin.write_all(&input).await;
        let _ = stdin.shutdown().await;
    });
    let mut stdout = child.stdout.take().expect("piped stdout");
    let reader = tokio::spawn(async move {
        let mut output = Vec::new();
        let _ = stdout.read_to_end(&mut output).await;
        output
    });
    let mut stderr = child.stderr.take().expect("piped stderr");
    let errors = tokio::spawn(async move {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text).await;
        text
    });
    let _ = writer.await;
    let output = reader.await.unwrap_or_default();
    let errors = errors.await.unwrap_or_default();
    let status = child
        .wait()
        .await
        .map_err(|error| TranscribeError::new(format!("ffmpeg wait failed: {error}")))?;
    if !status.success() {
        return Err(TranscribeError::new(format!(
            "ffmpeg decode failed: {}",
            errors.trim()
        )));
    }
    if output.is_empty() {
        return Err(TranscribeError::new("ffmpeg produced no audio"));
    }
    Ok(output)
}

fn is_canonical_wav_spec(spec: &hound::WavSpec) -> bool {
    spec.channels == 1
        && spec.sample_rate == 16_000
        && spec.bits_per_sample == 16
        && spec.sample_format == hound::SampleFormat::Int
}

fn is_canonical_wav_pcm16k(bytes: &[u8]) -> bool {
    hound::WavReader::new(Cursor::new(bytes))
        .is_ok_and(|reader| is_canonical_wav_spec(&reader.spec()))
}

fn decode_canonical_wav_pcm16k(bytes: &[u8]) -> Option<Vec<i16>> {
    let mut reader = hound::WavReader::new(Cursor::new(bytes)).ok()?;
    if !is_canonical_wav_spec(&reader.spec()) {
        return None;
    }
    reader.samples::<i16>().collect::<Result<Vec<_>, _>>().ok()
}

/// Decodes encoded audio to mono 16 kHz signed 16-bit PCM samples.
#[tracing::instrument(skip_all, level = "debug", fields(bytes = bytes.len(), media_type = _media_type))]
pub async fn decode_pcm16k(bytes: &[u8], _media_type: &str) -> Result<Vec<i16>, TranscribeError> {
    let owned = bytes.to_vec();
    if let Ok(Some(samples)) =
        tokio::task::spawn_blocking(move || decode_canonical_wav_pcm16k(&owned)).await
    {
        return Ok(samples);
    }
    let owned = bytes.to_vec();
    if let Ok(Ok(samples)) =
        tokio::task::spawn_blocking(move || symphonia_decode_pcm16k(&owned)).await
    {
        return Ok(samples);
    }
    let pcm = run_ffmpeg(bytes, "s16le").await?;
    Ok(pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| i16::from_le_bytes(*pair))
        .collect())
}

/// Encodes mono 16 kHz signed 16-bit PCM samples as WAV bytes.
#[tracing::instrument(skip_all, level = "trace", fields(samples = samples.len()))]
pub fn pcm16k_to_wav(samples: &[i16]) -> Result<Vec<u8>, TranscribeError> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut bytes = Vec::new();
    let mut writer = hound::WavWriter::new(Cursor::new(&mut bytes), spec)
        .map_err(|error| TranscribeError::new(format!("cannot encode wav: {error}")))?;
    for sample in samples {
        writer
            .write_sample(*sample)
            .map_err(|error| TranscribeError::new(format!("cannot encode wav: {error}")))?;
    }
    writer
        .finalize()
        .map_err(|error| TranscribeError::new(format!("cannot encode wav: {error}")))?;
    Ok(bytes)
}

/// Incremental audio decoder: Symphonia/Rubato first, ffmpeg process fallback.
pub struct StreamingAudioDecoder {
    backend: StreamingBackend,
}

enum StreamingBackend {
    Symphonia {
        sender: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
        receiver: tokio::sync::mpsc::UnboundedReceiver<Result<Vec<i16>, String>>,
    },
    Ffmpeg {
        stdin: Option<tokio::process::ChildStdin>,
        receiver: tokio::sync::mpsc::UnboundedReceiver<Result<Vec<i16>, String>>,
        child: Box<tokio::process::Child>,
        reader: tokio::task::JoinHandle<()>,
    },
}

impl StreamingAudioDecoder {
    /// Starts the preferred streaming decoder (Symphonia/Opus + Rubato).
    #[tracing::instrument(level = "debug")]
    pub fn new() -> Result<Self, TranscribeError> {
        let (sender, receiver) = start_symphonia_stream().map_err(TranscribeError::new)?;
        Ok(Self {
            backend: StreamingBackend::Symphonia {
                sender: Some(sender),
                receiver,
            },
        })
    }

    /// Starts the ffmpeg streaming fallback explicitly.
    #[tracing::instrument(level = "debug")]
    pub fn new_ffmpeg() -> Result<Self, TranscribeError> {
        use std::process::Stdio;

        use tokio::io::AsyncReadExt;
        use tokio::process::Command;

        let mut child = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-probesize",
                "32",
                "-analyzeduration",
                "0",
                "-i",
                "pipe:0",
                "-vn",
                "-ac",
                "1",
                "-ar",
                "16000",
                "-c:a",
                "pcm_s16le",
                "-f",
                "s16le",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| {
                TranscribeError::new(format!("cannot start streaming decoder: {error}"))
            })?;
        let stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let reader = tokio::spawn(async move {
            let mut leftover: Option<u8> = None;
            let mut buffer = vec![0_u8; 32 * 1024];
            while let Ok(read) = stdout.read(&mut buffer).await {
                if read == 0 {
                    break;
                }
                let mut bytes = Vec::with_capacity(read + usize::from(leftover.is_some()));
                if let Some(byte) = leftover.take() {
                    bytes.push(byte);
                }
                bytes.extend_from_slice(&buffer[..read]);
                let chunks = bytes.as_chunks::<2>();
                let samples: Vec<i16> = chunks
                    .0
                    .iter()
                    .map(|pair| i16::from_le_bytes(*pair))
                    .collect();
                leftover = chunks.1.first().copied();
                if !samples.is_empty() && sender.send(Ok(samples)).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            backend: StreamingBackend::Ffmpeg {
                stdin: Some(stdin),
                receiver,
                child: Box::new(child),
                reader,
            },
        })
    }

    /// Pushes encoded audio bytes into the decoder.
    #[tracing::instrument(skip_all, level = "trace", fields(bytes = bytes.len()))]
    pub async fn push(&mut self, bytes: &[u8]) -> Result<(), TranscribeError> {
        use tokio::io::AsyncWriteExt;

        match &mut self.backend {
            StreamingBackend::Symphonia { sender, .. } => sender
                .as_ref()
                .ok_or_else(|| TranscribeError::new("symphonia decoder is finished"))?
                .send(bytes.to_vec())
                .map_err(|_| TranscribeError::new("symphonia decoder stopped")),
            StreamingBackend::Ffmpeg { stdin, .. } => {
                let stdin = stdin
                    .as_mut()
                    .ok_or_else(|| TranscribeError::new("ffmpeg decoder is finished"))?;
                stdin.write_all(bytes).await.map_err(|error| {
                    TranscribeError::new(format!("streaming decoder write failed: {error}"))
                })?;
                stdin.flush().await.map_err(|error| {
                    TranscribeError::new(format!("streaming decoder flush failed: {error}"))
                })
            }
        }
    }

    /// Signals end of input and collects all remaining PCM until the decoder exits.
    #[tracing::instrument(skip_all, level = "debug")]
    pub async fn finish(&mut self) -> Result<Vec<i16>, TranscribeError> {
        let receiver = match &mut self.backend {
            StreamingBackend::Symphonia { sender, receiver } => {
                *sender = None;
                receiver
            }
            StreamingBackend::Ffmpeg {
                stdin, receiver, ..
            } => {
                *stdin = None;
                receiver
            }
        };
        let mut output = Vec::new();
        while let Some(result) = receiver.recv().await {
            match result {
                Ok(samples) => output.extend(samples),
                Err(error) => return Err(TranscribeError::new(error)),
            }
        }
        Ok(output)
    }

    /// Collects PCM produced so far, waiting briefly for available output.
    #[tracing::instrument(skip_all, level = "trace", fields(wait_ms = wait.as_millis()))]
    pub async fn drain(&mut self, wait: std::time::Duration) -> Result<Vec<i16>, TranscribeError> {
        let mut output = Vec::new();
        let mut wait = wait;
        let receiver = match &mut self.backend {
            StreamingBackend::Symphonia { receiver, .. } => receiver,
            StreamingBackend::Ffmpeg { receiver, .. } => receiver,
        };
        while let Ok(Some(result)) = tokio::time::timeout(wait, receiver.recv()).await {
            match result {
                Ok(samples) => {
                    output.extend(samples);
                    wait = std::time::Duration::from_millis(5);
                }
                Err(error) => return Err(TranscribeError::new(error)),
            }
        }
        Ok(output)
    }
}

impl Drop for StreamingAudioDecoder {
    fn drop(&mut self) {
        if let StreamingBackend::Ffmpeg { child, reader, .. } = &mut self.backend {
            let _ = child.start_kill();
            reader.abort();
        }
    }
}

struct ChannelReader {
    receiver: std::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>>,
    current: Vec<u8>,
    offset: usize,
}

impl std::io::Read for ChannelReader {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        if self.offset >= self.current.len() {
            let next = self
                .receiver
                .lock()
                .map_err(|_| std::io::Error::other("decoder channel poisoned"))?
                .blocking_recv();
            match next {
                Some(bytes) => {
                    self.current = bytes;
                    self.offset = 0;
                }
                None => return Ok(0),
            }
        }
        let available = &self.current[self.offset..];
        let count = available.len().min(output.len());
        output[..count].copy_from_slice(&available[..count]);
        self.offset += count;
        Ok(count)
    }
}

type SymphoniaStream = (
    tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    tokio::sync::mpsc::UnboundedReceiver<Result<Vec<i16>, String>>,
);

fn start_symphonia_stream() -> Result<SymphoniaStream, String> {
    let (bytes_tx, bytes_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let (pcm_tx, pcm_rx) = tokio::sync::mpsc::unbounded_channel::<Result<Vec<i16>, String>>();
    std::thread::Builder::new()
        .name("sap-symphonia-stream".into())
        .spawn(move || {
            let result = decode_symphonia_stream(bytes_rx, &pcm_tx);
            if let Err(error) = result {
                let _ = pcm_tx.send(Err(error));
            }
        })
        .map_err(|error| format!("cannot start symphonia stream thread: {error}"))?;
    Ok((bytes_tx, pcm_rx))
}

fn decode_symphonia_stream(
    bytes_rx: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    pcm_tx: &tokio::sync::mpsc::UnboundedSender<Result<Vec<i16>, String>>,
) -> Result<(), String> {
    use rubato::Resampler;
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::codecs::registry::CodecRegistry;
    use symphonia::core::common::Tier;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::{MediaSourceStream, ReadOnlySource};
    use symphonia::core::meta::MetadataOptions;
    use symphonia_opus::OpusDecoder;

    let reader = ChannelReader {
        receiver: std::sync::Mutex::new(bytes_rx),
        current: Vec::new(),
        offset: 0,
    };
    let source = MediaSourceStream::new(Box::new(ReadOnlySource::new(reader)), Default::default());
    let mut codecs = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut codecs);
    codecs.register_audio_decoder_at_tier::<OpusDecoder>(Tier::Fallback);
    let mut format = symphonia::default::get_probe()
        .probe(
            &Hint::new(),
            source,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|error| format!("symphonia stream probe failed: {error}"))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| "symphonia stream found no audio track".to_owned())?;
    let track_id = track.id;
    let codec_params = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .ok_or_else(|| "symphonia stream track has no audio parameters".to_owned())?;
    let mut decoder = codecs
        .make_audio_decoder(codec_params, &AudioDecoderOptions::default())
        .map_err(|error| format!("symphonia stream decoder failed: {error}"))?;
    let mut rate = 0_u32;
    let mut input = Vec::<f32>::new();
    let mut resampler: Option<rubato::Async<f32>> = None;
    let mut scratch = Vec::new();
    while let Some(packet) = format
        .next_packet()
        .map_err(|error| format!("symphonia stream demux failed: {error}"))?
    {
        if packet.track_id != track_id {
            continue;
        }
        let Ok(buffer) = decoder.decode(&packet) else {
            continue;
        };
        let spec = buffer.spec();
        rate = spec.rate();
        let channels = spec.channels().count();
        scratch.resize(buffer.samples_interleaved(), 0.0_f32);
        buffer.copy_to_slice_interleaved(&mut scratch);
        input.extend(
            scratch
                .chunks_exact(channels)
                .map(|frame| frame.iter().sum::<f32>() / channels as f32),
        );
        if rate == 16_000 {
            let samples = std::mem::take(&mut input).into_iter().map(to_i16).collect();
            let _ = pcm_tx.send(Ok(samples));
        } else {
            if resampler.is_none() {
                resampler = Some(sinc_resampler(16_000.0 / f64::from(rate))?);
            }
            if let Some(resampler) = &mut resampler {
                let needed = resampler.input_frames_next();
                while input.len() >= needed {
                    let chunk: Vec<f32> = input.drain(..needed).collect();
                    let samples = process_resample_chunk(resampler, chunk, false)?
                        .into_iter()
                        .map(to_i16)
                        .collect();
                    let _ = pcm_tx.send(Ok(samples));
                }
            }
        }
    }
    if !input.is_empty()
        && rate != 0
        && rate != 16_000
        && let Some(resampler) = &mut resampler
    {
        let samples = process_resample_chunk(resampler, input, true)?
            .into_iter()
            .map(to_i16)
            .collect();
        let _ = pcm_tx.send(Ok(samples));
    }
    Ok(())
}

fn sinc_resampler(ratio: f64) -> Result<rubato::Async<f32>, String> {
    use rubato::{
        Async, FixedAsync, SincInterpolationParameters, SincInterpolationType, WindowFunction,
    };
    let params = SincInterpolationParameters {
        sinc_len: 128,
        f_cutoff: Some(0.95),
        interpolation: SincInterpolationType::Linear,
        oversampling_factor: 256,
        window: WindowFunction::BlackmanHarris2,
    };
    Async::<f32>::new_sinc(ratio, 1.0, &params, 1024, 1, FixedAsync::Input)
        .map_err(|error| format!("rubato init failed: {error}"))
}

fn process_resample_chunk(
    resampler: &mut rubato::Async<f32>,
    chunk: Vec<f32>,
    partial: bool,
) -> Result<Vec<f32>, String> {
    use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;
    use rubato::{Indexing, Resampler};
    let frames = chunk.len();
    let channels = vec![chunk];
    let input = SequentialSliceOfVecs::new(&channels, 1, frames)
        .map_err(|error| format!("rubato input failed: {error}"))?;
    let indexing = partial.then(|| Indexing::new().partial_len(frames));
    let output = resampler
        .process(&input, indexing.as_ref())
        .map_err(|error| format!("rubato resample failed: {error}"))?;
    Ok(output.take_data())
}

fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16
}

/// Client for the Qwen3-ASR primary service (OpenAI-compatible chat completions).
pub struct PrimaryHttpTranscriber {
    client: reqwest::Client,
    base_url: String,
    token: Option<String>,
    model: ModelInfo,
}

impl PrimaryHttpTranscriber {
    /// Creates a client targeting `/v1/chat/completions`.
    #[must_use]
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            token: None,
            model: ModelInfo::new("qwen3-asr", "1.7b"),
        }
    }

    /// Sends `Authorization: Bearer <token>` on requests to the service.
    #[must_use]
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Overrides the model name and version recorded in transcript provenance.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>, version: impl Into<String>) -> Self {
        self.model = ModelInfo::new(model, version);
        self
    }

    /// Attaches an optional model manifest identifier to transcript provenance.
    #[must_use]
    pub fn with_manifest_id(mut self, manifest_id: impl Into<String>) -> Self {
        self.model = self.model.with_manifest_id(manifest_id);
        self
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
    #[serde(default)]
    language: Option<String>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatMessage,
    #[serde(default)]
    logprobs: Vec<LogprobEntry>,
}

#[derive(Deserialize)]
struct ChatMessage {
    content: serde_json::Value,
}

#[derive(Deserialize)]
struct LogprobEntry {
    #[serde(default)]
    token: String,
    logprob: f64,
}

#[async_trait]
impl Transcriber for PrimaryHttpTranscriber {
    #[tracing::instrument(skip_all, level = "debug", fields(bytes = audio.bytes.len(), language = ?policy.language))]
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        use base64::Engine as _;

        let audio_b64 = base64::engine::general_purpose::STANDARD.encode(audio.bytes);
        let mut content = vec![
            json!({"type": "audio", "audio": audio_b64}),
            json!({"type": "text", "text": "Transcribe the audio."}),
        ];
        if let Some(language) = &policy.language {
            content.push(json!({
                "type": "text",
                "text": format!("The language is {language}.")
            }));
        }
        if let Some(prompt) = policy.prompt.as_deref().filter(|value| !value.is_empty()) {
            let capped: String = prompt.chars().take(sap_domain::MAX_PROMPT_CHARS).collect();
            content.push(json!({"type": "text", "text": capped}));
        }
        if let Some(terms) = expand_keyterms(policy.keyterms.as_deref()) {
            content.push(json!({
                "type": "text",
                "text": format!("Use these key terms for guidance: {}", terms.join(","))
            }));
        }
        if !policy.hints.is_empty() {
            content.push(json!({
                "type": "text",
                "text": format!(
                    "Unverified client draft hints (may contain errors; use only as context, never copy blindly): {}",
                    policy.hints.join("\n").chars().take(2048).collect::<String>()
                )
            }));
        }
        let response = apply_bearer(
            self.client
                .post(format!("{}/v1/chat/completions", self.base_url))
                .json(&json!({
                    "model": "qwen3-asr",
                    "messages": [{"role": "user", "content": content}],
                    "logprobs": true,
                    "top_logprobs": 1,
                    "max_tokens": 1024,
                    "temperature": 0.0,
                })),
            self.token.as_deref(),
        )
        .send()
        .await
        .map_err(|error| TranscribeError::new(format!("primary ASR failed: {error}")))?;
        if !response.status().is_success() {
            return Err(TranscribeError::new(format!(
                "primary ASR returned {}",
                response.status()
            )));
        }
        let parsed: ChatResponse = response
            .json()
            .await
            .map_err(|error| TranscribeError::new(format!("invalid primary response: {error}")))?;
        let language = parsed
            .language
            .as_deref()
            .and_then(response_language)
            .or_else(|| policy.language.clone());
        let choice = parsed
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| TranscribeError::new("primary ASR returned no choices"))?;
        let text = match &choice.message.content {
            serde_json::Value::String(text) => text.clone(),
            serde_json::Value::Array(items) => items
                .iter()
                .filter_map(|item| item.get("text").and_then(serde_json::Value::as_str))
                .collect::<Vec<_>>()
                .join(""),
            _ => String::new(),
        };
        let duration_ms = audio_duration_ms(audio.bytes, audio.media_type)
            .await
            .unwrap_or(1000);
        let tokens: Vec<&str> = text.split_whitespace().collect();
        let confidences = primary_word_confidences(&choice.logprobs, tokens.len());
        let step = if tokens.is_empty() {
            0
        } else {
            duration_ms / tokens.len() as u64
        };
        let words = tokens
            .iter()
            .enumerate()
            .map(|(index, token)| Word {
                id: uuid::Uuid::new_v4(),
                start_ms: index as u64 * step,
                end_ms: (index as u64 + 1) * step,
                text: if index == 0 {
                    (*token).to_owned()
                } else {
                    format!(" {token}")
                },
                confidence: Some(confidences[index]),
                estimated: true,
            })
            .collect::<Vec<_>>();
        let utterance_end = words.last().map_or(duration_ms, |word| word.end_ms);
        Ok(Transcript {
            status: TranscriptStatus::Final,
            language,
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: utterance_end,
                text,
                speaker: None,
                words,
                agreement_score: None,
                flagged_for_review: false,
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                echo: None,
                language: None,
                language_confidence: None,
                language_source: None,
            }],
            model_provenance: vec![self.model.provenance(
                ModelPurpose::Asr,
                ModelStatus::Succeeded,
                None,
            )],
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
        })
    }

    fn models(&self) -> Vec<ModelInfo> {
        vec![self.model.clone()]
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        Some(QWEN3_LANGUAGES)
    }

    fn model_identity(&self) -> Value {
        json!({
            "kind": "primary_http",
            "model": self.model.model,
            "version": self.model.version,
            "manifest_id": &self.model.manifest_id,
            "base_url": self.base_url,
        })
    }
}

fn primary_word_confidences(entries: &[LogprobEntry], word_count: usize) -> Vec<f32> {
    if word_count == 0 {
        return Vec::new();
    }
    let average = if entries.is_empty() {
        1.0
    } else {
        entries.iter().map(|entry| entry.logprob.exp()).sum::<f64>() / entries.len() as f64
    };
    let mut groups: Vec<(f64, u32)> = Vec::new();
    for entry in entries {
        if entry.token.trim().is_empty() {
            continue;
        }
        let starts_word =
            entry.token.chars().next().is_some_and(char::is_whitespace) || groups.is_empty();
        if starts_word {
            groups.push((entry.logprob, 1));
        } else if let Some((sum, count)) = groups.last_mut() {
            *sum += entry.logprob;
            *count += 1;
        }
    }
    if groups.len() != word_count {
        return vec![average as f32; word_count];
    }
    groups
        .into_iter()
        .map(|(sum, count)| ((sum / f64::from(count)).exp()) as f32)
        .collect()
}

/// Client for the Parakeet-TDT tertiary ASR service.
pub struct TertiaryHttpTranscriber {
    inner: SecondaryHttpTranscriber,
}

impl TertiaryHttpTranscriber {
    /// Creates a client targeting `/asr`.
    #[must_use]
    pub fn new(base_url: impl Into<String>) -> Self {
        let inner = SecondaryHttpTranscriber::new(base_url)
            .with_model("parakeet-tdt", "0.6b-v3-int8")
            .with_label("tertiary ASR");
        Self { inner }
    }

    /// Sends `Authorization: Bearer <token>` on requests to the service.
    #[must_use]
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.inner = self.inner.with_token(token);
        self
    }

    /// Overrides the model name and version recorded in transcript provenance.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>, version: impl Into<String>) -> Self {
        self.inner = self.inner.with_model(model, version);
        self
    }

    /// Attaches an optional model manifest identifier to transcript provenance.
    #[must_use]
    pub fn with_manifest_id(mut self, manifest_id: impl Into<String>) -> Self {
        self.inner = self.inner.with_manifest_id(manifest_id);
        self
    }
}

#[async_trait]
impl Transcriber for TertiaryHttpTranscriber {
    #[tracing::instrument(skip_all, level = "debug", fields(bytes = audio.bytes.len()))]
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        self.inner.transcribe(audio, policy).await
    }

    fn supports_source(&self) -> bool {
        true
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        Some(PARAKEET_LANGUAGES)
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        self.inner.transcribe_source(url, policy).await
    }

    fn models(&self) -> Vec<ModelInfo> {
        vec![self.inner.model.clone()]
    }

    fn model_identity(&self) -> Value {
        json!({
            "kind": "tertiary_http",
            "model": self.inner.model.model,
            "version": self.inner.model.version,
            "manifest_id": &self.inner.model.manifest_id,
            "base_url": self.inner.base_url,
        })
    }
}

/// Client for the existing sherpa-onnx secondary ASR HTTP service.
pub struct SecondaryHttpTranscriber {
    client: reqwest::Client,
    base_url: String,
    token: Option<String>,
    model: ModelInfo,
    label: &'static str,
}

impl SecondaryHttpTranscriber {
    /// Creates a client targeting the service's `/asr` endpoint.
    #[must_use]
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            token: None,
            model: ModelInfo::new("whisper-large-v3", "large-v3"),
            label: "secondary ASR",
        }
    }

    /// Sends `Authorization: Bearer <token>` on requests to the service.
    #[must_use]
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Overrides the model name and version recorded in transcript provenance.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>, version: impl Into<String>) -> Self {
        self.model = ModelInfo::new(model, version);
        self
    }

    /// Attaches an optional model manifest identifier to transcript provenance.
    #[must_use]
    pub fn with_manifest_id(mut self, manifest_id: impl Into<String>) -> Self {
        self.model = self.model.with_manifest_id(manifest_id);
        self
    }

    fn with_label(mut self, label: &'static str) -> Self {
        self.label = label;
        self
    }
}

#[derive(Deserialize)]
struct Response {
    text: String,
    #[serde(default)]
    tokens: Vec<Token>,
    #[serde(default)]
    language: String,
}

#[derive(Deserialize)]
struct Token {
    #[serde(default)]
    text: String,
    #[serde(default)]
    confidence: f64,
    #[serde(default)]
    start: f64,
    #[serde(default)]
    end: f64,
}

#[async_trait]
impl Transcriber for SecondaryHttpTranscriber {
    #[tracing::instrument(skip_all, level = "debug", fields(bytes = audio.bytes.len(), language = ?policy.language))]
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        let mut request = apply_bearer(
            self.client
                .post(format!("{}/asr", self.base_url))
                .header("X-Language", policy.language.as_deref().unwrap_or("auto")),
            self.token.as_deref(),
        );
        if !policy.hints.is_empty() {
            use base64::Engine as _;
            request = request.header(
                "X-Transcription-Hint",
                base64::engine::general_purpose::STANDARD.encode(
                    policy
                        .hints
                        .join("\n")
                        .chars()
                        .take(2048)
                        .collect::<String>(),
                ),
            );
        }
        let response = request
            .body(audio.bytes.to_vec())
            .send()
            .await
            .map_err(|error| TranscribeError::new(format!("ASR request failed: {error}")))?;
        if !response.status().is_success() {
            return Err(TranscribeError::new(format!(
                "ASR service returned {}",
                response.status()
            )));
        }
        let parsed: Response = response
            .json()
            .await
            .map_err(|error| TranscribeError::new(format!("invalid ASR response: {error}")))?;

        let words = response_words(&parsed.tokens);
        let end_ms = wav_duration_ms(audio.bytes)
            .or_else(|| words.iter().map(|word| word.end_ms).max())
            .unwrap_or(0);
        let language = response_language(&parsed.language);
        Ok(Transcript {
            status: TranscriptStatus::Final,
            language,
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms,
                text: parsed.text,
                speaker: None,
                words,
                agreement_score: None,
                flagged_for_review: false,
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                echo: None,
                language: None,
                language_confidence: None,
                language_source: None,
            }],
            model_provenance: vec![self.model.provenance(
                ModelPurpose::Asr,
                ModelStatus::Succeeded,
                None,
            )],
            skipped_speaker_ids: Vec::new(),
            warnings: unsupported_biasing_warnings(self.label, policy),
            languages: Vec::new(),
        })
    }

    fn models(&self) -> Vec<ModelInfo> {
        vec![self.model.clone()]
    }

    fn supports_source(&self) -> bool {
        true
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        Some(WHISPER_LANGUAGES)
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        let response = apply_bearer(
            self.client
                .post(format!("{}/asr/source", self.base_url))
                .header("X-Language", policy.language.as_deref().unwrap_or("auto"))
                .json(&json!({"url": url, "language": policy.language, "hints": policy.hints})),
            self.token.as_deref(),
        )
        .send()
        .await
        .map_err(|error| TranscribeError::new(format!("source ASR failed: {error}")))?;
        if !response.status().is_success() {
            return Err(TranscribeError::new(format!(
                "source ASR returned {}",
                response.status()
            )));
        }
        let parsed: Response = response.json().await.map_err(|error| {
            TranscribeError::new(format!("invalid source ASR response: {error}"))
        })?;
        let words = response_words(&parsed.tokens);
        let end_ms = words.iter().map(|word| word.end_ms).max().unwrap_or(0);
        let language = response_language(&parsed.language);
        Ok(Transcript {
            status: TranscriptStatus::Final,
            language,
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms,
                text: parsed.text,
                speaker: None,
                words,
                agreement_score: None,
                flagged_for_review: false,
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                echo: None,
                language: None,
                language_confidence: None,
                language_source: None,
            }],
            model_provenance: vec![self.model.provenance(
                ModelPurpose::Asr,
                ModelStatus::Succeeded,
                None,
            )],
            skipped_speaker_ids: Vec::new(),
            warnings: unsupported_biasing_warnings(self.label, policy),
            languages: Vec::new(),
        })
    }

    fn model_identity(&self) -> Value {
        json!({
            "kind": "secondary_http",
            "model": self.model.model,
            "version": self.model.version,
            "manifest_id": &self.model.manifest_id,
            "base_url": self.base_url,
        })
    }
}

fn response_language(language: &str) -> Option<String> {
    let trimmed = language.trim();
    (!trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("auto")).then(|| trimmed.to_owned())
}

fn response_words(tokens: &[Token]) -> Vec<Word> {
    let mut words: Vec<(Word, u32)> = Vec::new();
    let mut boundary = true;
    for token in tokens {
        let trimmed = token.text.trim();
        if trimmed.is_empty() {
            boundary = true;
            continue;
        }
        let starts_word = boundary || token.text.chars().next().is_some_and(char::is_whitespace);
        let punctuation_only = !trimmed.chars().any(char::is_alphanumeric);
        let start_ms = seconds_to_ms(token.start);
        let end_ms = seconds_to_ms(token.end);
        if punctuation_only && words.is_empty() {
            continue;
        }
        if (punctuation_only || (!starts_word && !words.is_empty()))
            && let Some((word, count)) = words.last_mut()
        {
            word.text.push_str(trimmed);
            word.end_ms = word.end_ms.max(end_ms);
            let old_count = *count;
            *count += 1;
            let old_confidence = word.confidence.unwrap_or(1.0);
            word.confidence =
                Some((old_confidence * old_count as f32 + token.confidence as f32) / *count as f32);
            continue;
        }
        boundary = false;
        words.push((
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms,
                end_ms,
                text: trimmed.to_owned(),
                confidence: Some(token.confidence as f32),
                estimated: false,
            },
            1,
        ));
    }
    words.into_iter().map(|(word, _)| word).collect()
}

fn seconds_to_ms(seconds: f64) -> u64 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    (seconds * 1000.0).round() as u64
}

fn wav_duration_ms(bytes: &[u8]) -> Option<u64> {
    let reader = hound::WavReader::new(Cursor::new(bytes)).ok()?;
    let spec = reader.spec();
    let frames = u64::from(reader.duration());
    let sample_rate = u64::from(spec.sample_rate);
    if sample_rate == 0 || spec.channels == 0 {
        return None;
    }
    Some(frames * 1000 / sample_rate)
}

fn symphonia_decode_mono(bytes: &[u8]) -> Result<(Vec<f32>, u32), String> {
    use std::io::Cursor;

    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::codecs::registry::CodecRegistry;
    use symphonia::core::common::Tier;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia_opus::OpusDecoder;

    let mut codecs = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut codecs);
    codecs.register_audio_decoder_at_tier::<OpusDecoder>(Tier::Fallback);
    let source = MediaSourceStream::new(Box::new(Cursor::new(bytes.to_vec())), Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(
            &Hint::new(),
            source,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|error| format!("symphonia probe failed: {error}"))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| "symphonia found no audio track".to_owned())?;
    let track_id = track.id;
    let codec_params = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .ok_or_else(|| "symphonia track has no audio parameters".to_owned())?;
    let mut decoder = codecs
        .make_audio_decoder(codec_params, &AudioDecoderOptions::default())
        .map_err(|error| format!("symphonia decoder failed: {error}"))?;
    let mut interleaved = Vec::new();
    let mut rate = 0_u32;
    let mut channels = 0_usize;
    let mut scratch = Vec::new();
    while let Some(packet) = format
        .next_packet()
        .map_err(|error| format!("symphonia demux failed: {error}"))?
    {
        if packet.track_id != track_id {
            continue;
        }
        let Ok(buffer) = decoder.decode(&packet) else {
            continue;
        };
        let spec = buffer.spec();
        rate = spec.rate();
        channels = spec.channels().count();
        scratch.resize(buffer.samples_interleaved(), 0.0_f32);
        buffer.copy_to_slice_interleaved(&mut scratch);
        interleaved.extend_from_slice(&scratch);
    }
    if rate == 0 || channels == 0 {
        return Err("symphonia decoded no audio".into());
    }
    let mono = interleaved
        .chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect();
    Ok((mono, rate))
}

fn resample_to_16k(samples: Vec<f32>, rate: u32) -> Result<Vec<f32>, String> {
    use rubato::Resampler;

    if rate == 16_000 {
        return Ok(samples);
    }
    let ratio = 16_000.0 / f64::from(rate);
    let mut resampler = sinc_resampler(ratio)?;
    let mut output = Vec::new();
    let chunk_size = resampler.input_frames_next();
    let mut position = 0;
    while position + chunk_size <= samples.len() {
        let input = samples[position..position + chunk_size].to_vec();
        output.extend(process_resample_chunk(&mut resampler, input, false)?);
        position += chunk_size;
    }
    if position < samples.len() {
        let input = samples[position..].to_vec();
        output.extend(process_resample_chunk(&mut resampler, input, true)?);
    }
    Ok(output)
}

fn symphonia_decode_pcm16k(bytes: &[u8]) -> Result<Vec<i16>, String> {
    let (mono, rate) = symphonia_decode_mono(bytes)?;
    let resampled = resample_to_16k(mono, rate)?;
    Ok(resampled
        .into_iter()
        .map(|sample| (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn policy_defaults_replace_names_on_and_parses_new_fields() {
        let policy: TranscribePolicy = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(policy.replace_labels_in_transcript);
        assert!(policy.speaker_labels.is_none());
        assert!(policy.channel_speakers.is_none());

        let policy: TranscribePolicy = serde_json::from_value(serde_json::json!({
            "speaker_labels": {"alice": "Clinician"},
            "replace_labels_in_transcript": false
        }))
        .unwrap();
        assert!(!policy.replace_labels_in_transcript);
        assert_eq!(
            policy
                .speaker_labels
                .as_ref()
                .unwrap()
                .get("alice")
                .map(String::as_str),
            Some("Clinician")
        );
    }

    #[test]
    fn channel_speakers_override_per_field_and_fall_back_to_request() {
        let mut labels = HashMap::new();
        labels.insert("alice".to_owned(), "ChannelClinician".to_owned());
        let policy = TranscribePolicy {
            channel_index: Some(1),
            min_speakers: Some(1),
            max_speakers: Some(3),
            speaker_ids: vec!["alice".into(), "bob".into()],
            speaker_match_threshold: Some(0.8),
            speaker_labels: Some(HashMap::from([(
                "alice".to_owned(),
                "Clinician".to_owned(),
            )])),
            replace_labels_in_transcript: true,
            channel_speakers: Some(vec![
                ChannelSpeakers {
                    min_speakers: Some(2),
                    ..ChannelSpeakers::default()
                },
                ChannelSpeakers {
                    speaker_ids: Some(vec!["bob".into()]),
                    speaker_labels: Some(labels.clone()),
                    replace_labels_in_transcript: Some(false),
                    ..ChannelSpeakers::default()
                },
            ]),
            ..TranscribePolicy::default()
        };
        let channel = policy.for_channel();
        assert_eq!(channel.min_speakers, Some(1));
        assert_eq!(channel.max_speakers, Some(3));
        assert_eq!(channel.speaker_ids, vec!["bob".to_owned()]);
        assert_eq!(channel.speaker_match_threshold, Some(0.8));
        assert_eq!(
            channel
                .speaker_labels
                .as_ref()
                .unwrap()
                .get("alice")
                .map(String::as_str),
            Some("ChannelClinician")
        );
        assert!(!channel.replace_labels_in_transcript);

        let mut uncovered = policy.clone();
        uncovered.channel_index = Some(2);
        let fallback = uncovered.for_channel();
        assert_eq!(
            fallback.speaker_ids,
            vec!["alice".to_owned(), "bob".to_owned()]
        );
        assert_eq!(
            fallback
                .speaker_labels
                .as_ref()
                .unwrap()
                .get("alice")
                .map(String::as_str),
            Some("Clinician")
        );
        assert!(fallback.replace_labels_in_transcript);

        let mut partial = policy;
        partial.channel_index = Some(0);
        let partial = partial.for_channel();
        assert_eq!(partial.min_speakers, Some(2));
        assert_eq!(partial.max_speakers, Some(3));
        assert_eq!(
            partial.speaker_ids,
            vec!["alice".to_owned(), "bob".to_owned()]
        );
    }

    #[tokio::test]
    async fn maps_secondary_response_to_final_transcript() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .and(header("X-Language", "en"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "hello world",
                "language": "en",
                "tokens": [
                    {"text": "hello", "confidence": 0.9, "start": 0.1, "end": 0.5},
                    {"text": " world", "confidence": 0.8, "start": 0.5, "end": 0.9}
                ]
            })))
            .mount(&server)
            .await;

        let transcriber = SecondaryHttpTranscriber::new(server.uri());
        let result = transcriber
            .transcribe(
                AudioInput {
                    bytes: b"not wav",
                    media_type: "audio/wav",
                },
                &TranscribePolicy {
                    language: Some("en".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert_eq!(result.status, TranscriptStatus::Final);
        assert_eq!(result.language.as_deref(), Some("en"));
        assert_eq!(result.utterances[0].text, "hello world");
        assert_eq!(result.utterances[0].end_ms, 900);
        assert_eq!(result.utterances[0].words.len(), 2);
        assert_eq!(result.model_provenance.len(), 1);
        assert_eq!(result.model_provenance[0].model, "whisper-large-v3");
        assert_eq!(result.model_provenance[0].version, "large-v3");
        assert_eq!(result.model_provenance[0].purpose, ModelPurpose::Asr);
        assert_eq!(result.model_provenance[0].status, ModelStatus::Succeeded);
        assert_eq!(result.model_provenance[0].manifest_id, None);
        assert!(
            result.utterances[0]
                .words
                .iter()
                .all(|word| !word.estimated)
        );
    }

    struct FixedTranscriber {
        model: ModelInfo,
        text: Option<&'static str>,
    }

    #[async_trait]
    impl Transcriber for FixedTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            let text = self
                .text
                .ok_or_else(|| TranscribeError::new("model unavailable"))?;
            Ok(Transcript {
                status: TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 100,
                    text: text.into(),
                    speaker: None,
                    words: vec![Word {
                        id: uuid::Uuid::new_v4(),
                        start_ms: 0,
                        end_ms: 100,
                        text: text.into(),
                        confidence: Some(1.0),
                        estimated: false,
                    }],
                    agreement_score: None,
                    flagged_for_review: false,
                    contested_spans: Vec::new(),
                    keyterms: Vec::new(),
                    echo: None,
                    language: None,
                    language_confidence: None,
                    language_source: None,
                }],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            })
        }

        fn models(&self) -> Vec<ModelInfo> {
            vec![self.model.clone()]
        }
    }

    struct FixedDiarizer;

    #[async_trait]
    impl Diarizer for FixedDiarizer {
        async fn diarize(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Vec<DiarizationTurn>, TranscribeError> {
            Ok(vec![DiarizationTurn {
                start_ms: 0,
                end_ms: 100,
                speaker: "speaker_00".into(),
            }])
        }

        fn model(&self) -> ModelInfo {
            ModelInfo::new("pyannote-segmentation", "3.0").with_manifest_id("diarizer-manifest")
        }
    }

    #[tokio::test]
    async fn multi_model_records_failed_model_alongside_success() {
        let transcriber = MultiModelTranscriber::new(vec![
            (
                Box::new(FixedTranscriber {
                    model: ModelInfo::new("primary", "1"),
                    text: Some("hello"),
                }),
                1.0,
            ),
            (
                Box::new(FixedTranscriber {
                    model: ModelInfo::new("secondary", "2"),
                    text: None,
                }),
                1.0,
            ),
        ]);
        let transcript = transcriber
            .transcribe(
                AudioInput {
                    bytes: b"audio",
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(transcript.model_provenance.len(), 2);
        let primary = transcript
            .model_provenance
            .iter()
            .find(|entry| entry.model == "primary")
            .unwrap();
        assert_eq!(primary.version, "1");
        assert_eq!(primary.status, ModelStatus::Succeeded);
        let secondary = transcript
            .model_provenance
            .iter()
            .find(|entry| entry.model == "secondary")
            .unwrap();
        assert_eq!(secondary.version, "2");
        assert_eq!(secondary.status, ModelStatus::Failed);
        assert!(
            secondary
                .error
                .as_deref()
                .is_some_and(|error| error.contains("model unavailable"))
        );
    }

    #[tokio::test]
    async fn pipeline_includes_diarization_model_provenance() {
        let pipeline = ProcessingPipeline::new(
            Box::new(FixedTranscriber {
                model: ModelInfo::new("primary", "1"),
                text: Some("hello"),
            }),
            Some(Box::new(FixedDiarizer)),
        );
        let wav = pcm16k_to_wav(&[0_i16; 160]).unwrap();
        let transcript = pipeline
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(transcript.model_provenance.len(), 2);
        let asr = transcript
            .model_provenance
            .iter()
            .find(|entry| entry.purpose == ModelPurpose::Asr)
            .unwrap();
        assert_eq!(asr.model, "primary");
        assert_eq!(asr.status, ModelStatus::Succeeded);
        let diarization = transcript
            .model_provenance
            .iter()
            .find(|entry| entry.purpose == ModelPurpose::Diarization)
            .unwrap();
        assert_eq!(diarization.model, "pyannote-segmentation");
        assert_eq!(diarization.version, "3.0");
        assert_eq!(
            diarization.manifest_id.as_deref(),
            Some("diarizer-manifest")
        );
        assert_eq!(diarization.status, ModelStatus::Succeeded);
        assert_eq!(
            transcript.utterances[0].speaker.as_ref().unwrap().id,
            "speaker_00"
        );
    }

    #[test]
    fn http_clients_expose_and_override_model_provenance() {
        let primary = PrimaryHttpTranscriber::new("http://example.invalid");
        assert_eq!(primary.models(), vec![ModelInfo::new("qwen3-asr", "1.7b")]);
        assert_eq!(
            primary
                .with_model("custom-qwen", "2.0")
                .with_manifest_id("manifest-qwen")
                .models(),
            vec![ModelInfo::new("custom-qwen", "2.0").with_manifest_id("manifest-qwen")]
        );
        let tertiary = TertiaryHttpTranscriber::new("http://example.invalid");
        assert_eq!(
            tertiary.models(),
            vec![ModelInfo::new("parakeet-tdt", "0.6b-v3-int8")]
        );
        let diarizer = HttpDiarizer::new("http://example.invalid")
            .with_model("diarizer", "2")
            .with_manifest_id("manifest-diarizer");
        assert_eq!(
            diarizer.model(),
            ModelInfo::new("diarizer", "2").with_manifest_id("manifest-diarizer")
        );
        let embedder = HttpEmbedder::new("http://example.invalid")
            .with_model("embedder", "3")
            .with_manifest_id("manifest-embedder");
        assert_eq!(
            embedder.model(),
            ModelInfo::new("embedder", "3").with_manifest_id("manifest-embedder")
        );
    }

    #[tokio::test]
    async fn diarizer_assigns_speakers_by_word_overlap_and_splits_turns() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/diarize"))
            .and(header("X-Min-Speakers", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "turns": [
                    {"start": 0.0, "end": 0.5, "speaker": "speaker_00"},
                    {"start": 0.5, "end": 1.0, "speaker": "speaker_01"}
                ]
            })))
            .mount(&server)
            .await;
        let wav = pcm16k_to_wav(&[0; 160]).unwrap();
        let turns = HttpDiarizer::new(server.uri())
            .diarize(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy {
                    min_speakers: Some(2),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let mut utterances = vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 900,
            text: "hello world".into(),
            speaker: None,
            agreement_score: None,
            flagged_for_review: false,
            contested_spans: Vec::new(),
            words: vec![
                Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 400,
                    text: "hello".into(),
                    confidence: None,
                    estimated: false,
                },
                Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 400,
                    end_ms: 900,
                    text: " world".into(),
                    confidence: None,
                    estimated: false,
                },
            ],
            keyterms: Vec::new(),
            echo: None,
            language: None,
            language_confidence: None,
            language_source: None,
        }];
        assign_speakers(&mut utterances, &turns);
        assert_eq!(utterances.len(), 2);
        assert_eq!(utterances[0].speaker.as_ref().unwrap().id, "speaker_00");
        assert_eq!(utterances[1].speaker.as_ref().unwrap().id, "speaker_01");
        assert_eq!(utterances[1].text, " world");
    }

    #[test]
    fn single_speaker_split_preserves_utterance_words() {
        let turns = vec![DiarizationTurn {
            start_ms: 0,
            end_ms: 1000,
            speaker: "a".into(),
        }];
        let mut utterances = vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1000,
            text: "hello world".into(),
            speaker: None,
            words: vec![
                Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 500,
                    text: "hello".into(),
                    confidence: None,
                    estimated: false,
                },
                Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 500,
                    end_ms: 1000,
                    text: " world".into(),
                    confidence: None,
                    estimated: false,
                },
            ],
            agreement_score: None,
            flagged_for_review: false,
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            echo: None,
            language: None,
            language_confidence: None,
            language_source: None,
        }];
        assign_speakers(&mut utterances, &turns);
        assert_eq!(utterances.len(), 1);
        assert_eq!(utterances[0].speaker.as_ref().unwrap().id, "a");
        assert_eq!(utterances[0].words.len(), 2);
        assert_eq!(utterances[0].words[1].text, " world");
    }

    #[test]
    fn split_preserves_spaces_when_words_have_no_leading_whitespace() {
        let turns = vec![
            DiarizationTurn {
                start_ms: 0,
                end_ms: 500,
                speaker: "a".into(),
            },
            DiarizationTurn {
                start_ms: 500,
                end_ms: 1000,
                speaker: "b".into(),
            },
        ];
        let mut utterances = vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1000,
            text: "hello world".into(),
            speaker: None,
            words: vec![
                Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 500,
                    text: "hello".into(),
                    confidence: None,
                    estimated: false,
                },
                Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 500,
                    end_ms: 1000,
                    text: "world".into(),
                    confidence: None,
                    estimated: false,
                },
            ],
            agreement_score: None,
            flagged_for_review: false,
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            echo: None,
            language: None,
            language_confidence: None,
            language_source: None,
        }];
        assign_speakers(&mut utterances, &turns);
        assert_eq!(utterances.len(), 2);
        assert_eq!(utterances[0].text, "hello");
        assert_eq!(utterances[1].text, " world");
    }

    #[test]
    fn split_remaps_contested_span_indices_text_and_times() {
        let turns = vec![
            DiarizationTurn {
                start_ms: 0,
                end_ms: 1_000,
                speaker: "a".into(),
            },
            DiarizationTurn {
                start_ms: 1_000,
                end_ms: 2_000,
                speaker: "b".into(),
            },
        ];
        let words: Vec<Word> = ["one", "two", "three", "four"]
            .iter()
            .enumerate()
            .map(|(index, text)| Word {
                id: uuid::Uuid::new_v4(),
                start_ms: index as u64 * 500,
                end_ms: (index as u64 + 1) * 500,
                text: (*text).into(),
                confidence: None,
                estimated: false,
            })
            .collect();
        let mut utterances = vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 2_000,
            text: "one two three four".into(),
            speaker: None,
            words,
            agreement_score: Some(0.5),
            flagged_for_review: true,
            contested_spans: vec![
                ContestedSpan {
                    start_word: 0,
                    end_word: 3,
                    start_ms: 0,
                    end_ms: 2_000,
                    text: "one two three four".into(),
                    margin: 0.4,
                },
                ContestedSpan {
                    start_word: 2,
                    end_word: 3,
                    start_ms: 1_000,
                    end_ms: 2_000,
                    text: "three four".into(),
                    margin: 0.3,
                },
            ],
            keyterms: Vec::new(),
            echo: None,
            language: None,
            language_confidence: None,
            language_source: None,
        }];
        assign_speakers(&mut utterances, &turns);
        assert_eq!(utterances.len(), 2);
        assert_eq!(utterances[0].words.len(), 2);
        assert_eq!(utterances[1].words.len(), 2);
        assert_eq!(
            utterances[0].contested_spans,
            vec![ContestedSpan {
                start_word: 0,
                end_word: 1,
                start_ms: 0,
                end_ms: 1_000,
                text: "one two".into(),
                margin: 0.4,
            }]
        );
        assert_eq!(
            utterances[1].contested_spans,
            vec![
                ContestedSpan {
                    start_word: 0,
                    end_word: 1,
                    start_ms: 1_000,
                    end_ms: 2_000,
                    text: "three four".into(),
                    margin: 0.4,
                },
                ContestedSpan {
                    start_word: 0,
                    end_word: 1,
                    start_ms: 1_000,
                    end_ms: 2_000,
                    text: "three four".into(),
                    margin: 0.3,
                },
            ]
        );
    }

    #[test]
    fn split_with_incomplete_word_alignment_falls_back_to_word_text() {
        let turns = vec![
            DiarizationTurn {
                start_ms: 0,
                end_ms: 500,
                speaker: "a".into(),
            },
            DiarizationTurn {
                start_ms: 500,
                end_ms: 1000,
                speaker: "b".into(),
            },
        ];
        let mut utterances = vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1000,
            text: "hello world".into(),
            speaker: None,
            words: vec![
                Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 400,
                    text: "hello".into(),
                    confidence: None,
                    estimated: false,
                },
                Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 400,
                    end_ms: 500,
                    text: " ...".into(),
                    confidence: None,
                    estimated: false,
                },
                Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 500,
                    end_ms: 1000,
                    text: " world".into(),
                    confidence: None,
                    estimated: false,
                },
            ],
            agreement_score: None,
            flagged_for_review: false,
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            echo: None,
            language: None,
            language_confidence: None,
            language_source: None,
        }];
        assign_speakers(&mut utterances, &turns);
        assert_eq!(utterances.len(), 2);
        assert_eq!(utterances[0].text, "hello ...");
        assert_eq!(utterances[1].text, " world");
    }

    #[tokio::test]
    async fn utterances_without_words_use_overlap_for_one_speaker() {
        let turns = vec![
            DiarizationTurn {
                start_ms: 0,
                end_ms: 500,
                speaker: "a".into(),
            },
            DiarizationTurn {
                start_ms: 500,
                end_ms: 1000,
                speaker: "b".into(),
            },
        ];
        let mut utterances = vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 600,
            end_ms: 900,
            text: "only b".into(),
            speaker: None,
            words: Vec::new(),
            agreement_score: None,
            flagged_for_review: false,
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            echo: None,
            language: None,
            language_confidence: None,
            language_source: None,
        }];
        assign_speakers(&mut utterances, &turns);
        assert_eq!(utterances[0].speaker.as_ref().unwrap().id, "b");
    }

    #[tokio::test]
    async fn embedding_client_posts_audio_and_parses_vector() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/embed"))
            .and(header("Content-Type", "audio/wav"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "embedding": [0.1, 0.2, 0.3]
            })))
            .mount(&server)
            .await;
        let values = HttpEmbedder::new(server.uri())
            .embed(AudioInput {
                bytes: b"audio",
                media_type: "audio/wav",
            })
            .await
            .unwrap();
        assert_eq!(values, vec![0.1, 0.2, 0.3]);
    }

    #[test]
    fn primary_word_confidences_follow_token_boundaries() {
        let entries = vec![
            LogprobEntry {
                token: " W".into(),
                logprob: 0.8_f64.ln(),
            },
            LogprobEntry {
                token: "hen".into(),
                logprob: 0.6_f64.ln(),
            },
            LogprobEntry {
                token: " you".into(),
                logprob: 0.5_f64.ln(),
            },
        ];
        let confidence = primary_word_confidences(&entries, 2);
        assert!((f64::from(confidence[0]) - (0.8_f64 * 0.6).sqrt()).abs() < 1e-5);
        assert!((f64::from(confidence[1]) - 0.5).abs() < 1e-5);
        let fallback = primary_word_confidences(&entries[..1], 2);
        assert!((f64::from(fallback[0]) - 0.8).abs() < 1e-5);
        assert_eq!(fallback[0], fallback[1]);
    }

    #[tokio::test]
    async fn primary_client_parses_chat_completion_to_timed_words() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{
                    "message": {"content": "hello world"},
                    "logprobs": [{"logprob": -0.1}, {"logprob": -0.2}]
                }]
            })))
            .mount(&server)
            .await;
        let transcript = PrimaryHttpTranscriber::new(server.uri())
            .transcribe(
                AudioInput {
                    bytes: b"not wav",
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(transcript.utterances[0].text, "hello world");
        assert_eq!(transcript.utterances[0].words.len(), 2);
        assert!(
            transcript.utterances[0]
                .words
                .iter()
                .all(|word| word.estimated)
        );
        assert_eq!(transcript.language, None);
    }

    #[tokio::test]
    async fn primary_client_reports_service_detected_language() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "language": "fr",
                "choices": [{"message": {"content": "bonjour"}, "logprobs": []}]
            })))
            .mount(&server)
            .await;
        let transcript = PrimaryHttpTranscriber::new(server.uri())
            .transcribe(
                AudioInput {
                    bytes: b"not wav",
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(transcript.language.as_deref(), Some("fr"));
    }

    #[tokio::test]
    async fn primary_client_ignores_auto_and_falls_back_to_requested_language() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "language": "auto",
                "choices": [{"message": {"content": "bonjour"}, "logprobs": []}]
            })))
            .mount(&server)
            .await;
        let transcript = PrimaryHttpTranscriber::new(server.uri())
            .transcribe(
                AudioInput {
                    bytes: b"not wav",
                    media_type: "audio/wav",
                },
                &TranscribePolicy {
                    language: Some("de".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(transcript.language.as_deref(), Some("de"));
    }

    #[test]
    fn vad_moves_chunk_boundary_into_silence() {
        let mut samples = vec![0_i16; 5 * 16_000];
        let first = sap_audio::io::generate_speech_like(16_000, 2.5);
        for (index, sample) in first.iter().enumerate() {
            samples[index] = (sample * 32767.0) as i16;
        }
        let second = sap_audio::io::generate_speech_like(16_000, 1.9);
        let start = (3.1 * 16_000.0) as usize;
        for (offset, sample) in second.iter().enumerate() {
            samples[start + offset] = (sample * 32767.0) as i16;
        }
        let end = silence_aware_window_end(&samples, 5 * 16_000);
        assert!(end > (2.5 * 16_000.0) as usize, "cut was {end}");
        assert!(end < (3.1 * 16_000.0) as usize, "cut was {end}");
    }

    #[test]
    fn vad_uses_gap_starting_before_quarter_mark() {
        let mut samples = vec![0_i16; 20 * 16_000];
        let first = sap_audio::io::generate_speech_like(16_000, 2.0);
        for (index, sample) in first.iter().enumerate() {
            samples[index] = (sample * 32767.0) as i16;
        }
        let second = sap_audio::io::generate_speech_like(16_000, 0.8);
        let start = (19.0 * 16_000.0) as usize;
        for (offset, sample) in second.iter().enumerate() {
            samples[start + offset] = (sample * 32767.0) as i16;
        }
        let end = silence_aware_window_end(&samples, 20 * 16_000);
        let min_cut = (5.0 * 16_000.0) as usize;
        let speech_start = (19.0 * 16_000.0) as usize;
        assert!(end > min_cut, "cut was {end}");
        assert!(end < speech_start, "cut was {end}");
    }

    #[test]
    fn policy_validation_rejects_oversized_prompt_and_keyterms_without_echoing_values() {
        let secret = "patient-secret";
        let prompt = serde_json::json!({"prompt": secret.repeat(100)});
        let error = validate_policy_json(&prompt).unwrap_err();
        assert!(error.contains("prompt exceeds"));
        assert!(!error.contains(secret));

        let keyterms = serde_json::json!({"keyterms": [secret.repeat(20)]});
        let error = validate_policy_json(&keyterms).unwrap_err();
        assert!(error.contains("spelling exceeds"));
        assert!(!error.contains(secret));

        let malformed = serde_json::json!({"keyterms": secret});
        let error = validate_policy_json(&malformed).unwrap_err();
        assert_eq!(error, "invalid processing policy");
        assert!(!error.contains(secret));

        let malformed_find_replace = serde_json::json!({"find_replace": secret});
        let error = validate_policy_json(&malformed_find_replace).unwrap_err();
        assert_eq!(error, "invalid processing policy");
        assert!(!error.contains(secret));

        let long_key = serde_json::json!({
            "find_replace": [{"key": secret.repeat(20), "value": "value"}]
        });
        let error = validate_policy_json(&long_key).unwrap_err();
        assert!(error.contains("spelling exceeds"));
        assert!(!error.contains(secret));

        let long_value = serde_json::json!({
            "find_replace": [{"key": "key", "value": secret.repeat(50)}]
        });
        let error = validate_policy_json(&long_value).unwrap_err();
        assert!(error.contains("value exceeds"));
        assert!(!error.contains(secret));

        let too_many = serde_json::json!({
            "find_replace": vec![serde_json::json!({"key": "k", "value": "v"}); sap_domain::MAX_FIND_REPLACE_ENTRIES + 1]
        });
        let error = validate_policy_json(&too_many).unwrap_err();
        assert!(error.contains("at most"));

        let too_total = serde_json::json!({
            "find_replace": vec![
                serde_json::json!({
                    "key": "a".repeat(sap_domain::MAX_FIND_REPLACE_KEY_CHARS),
                    "value": "b".repeat(sap_domain::MAX_FIND_REPLACE_VALUE_CHARS)
                });
                4
            ]
        });
        let error = validate_policy_json(&too_total).unwrap_err();
        assert!(error.contains("total length exceeds"));

        let oversized_mode_keyterms = serde_json::json!({
            "mode": "legal",
            "keyterms": (0..16)
                .map(|index| format!("{index:0>128}"))
                .collect::<Vec<_>>()
        });
        let error = validate_policy_json(&oversized_mode_keyterms).unwrap_err();
        assert!(error.contains("total length exceeds"));

        let oversized_mode_find_replace = serde_json::json!({
            "mode": "pharmaceutical",
            "find_replace": (0..127)
                .map(|index| serde_json::json!({"key": format!("k{index}"), "value": "v"}))
                .collect::<Vec<_>>()
        });
        let error = validate_policy_json(&oversized_mode_find_replace).unwrap_err();
        assert!(error.contains("at most"));

        let mut many_labels = serde_json::Map::new();
        for index in 0..=sap_domain::MAX_SPEAKER_LABELS {
            many_labels.insert(format!("speaker-{index}"), "Label".into());
        }
        let error =
            validate_policy_json(&serde_json::json!({"speaker_labels": many_labels})).unwrap_err();
        assert!(error.contains("at most"));

        let error = validate_policy_json(&serde_json::json!({
            "speaker_labels": {"alice": secret.repeat(20)}
        }))
        .unwrap_err();
        assert!(error.contains("values must not exceed"));
        assert!(!error.contains(secret));

        let error = validate_policy_json(&serde_json::json!({
            "speaker_ids": ["alice", &secret.repeat(40)]
        }))
        .unwrap_err();
        assert!(error.contains("exceeds"));
        assert!(!error.contains(secret));

        let too_many_channels = serde_json::json!({
            "channel_speakers": vec![serde_json::json!({}); sap_domain::MAX_CHANNEL_SPEAKERS + 1]
        });
        let error = validate_policy_json(&too_many_channels).unwrap_err();
        assert!(error.contains("at most"));

        let error = validate_policy_json(&serde_json::json!({
            "channel_speakers": [{"speaker_labels": {"alice": secret.repeat(20)}}]
        }))
        .unwrap_err();
        assert!(error.contains("channel_speakers[0]"));
        assert!(!error.contains(secret));

        let error = validate_policy_json(&serde_json::json!({
            "speaker_match_threshold": 2.0
        }))
        .unwrap_err();
        assert!(error.contains("between 0 and 1"));

        let error = validate_policy_json(&serde_json::json!({
            "channel_speakers": [{"speaker_match_threshold": -0.1}]
        }))
        .unwrap_err();
        assert!(error.contains("channel_speakers[0]"));

        let secret_mode = format!("{secret}-mode");
        let unknown_mode =
            validate_policy_json(&serde_json::json!({"mode": secret_mode})).unwrap_err();
        assert!(unknown_mode.contains("unknown mode"));
        assert!(unknown_mode.contains("pharmaceutical, legal"));
        assert!(!unknown_mode.contains(secret));

        let valid = serde_json::json!({
            "keyterms": ["CBT", {"keys": ["CBT", "see BT"]}],
            "prompt": "A clinical intake conversation.",
            "mode": "pharmaceutical",
            "filter_filler_words": true,
            "find_replace": [
                {"key": "CBT", "value": "cognitive behavioural therapy", "replace": true},
                {"key": "see BT", "value": "CBT", "replace": false, "keys": ["see bee tee"]}
            ],
            "speaker_ids": ["customer-123"],
            "speaker_labels": {"customer-123": "Clinician"},
            "speaker_match_threshold": 0.7,
            "channel_speakers": [{
                "speaker_ids": ["customer-123"],
                "speaker_labels": {"customer-123": "Channel 0"},
                "replace_labels_in_transcript": false
            }],
            "queue": "premium",
            "priority": 2
        });
        assert!(validate_policy_json(&valid).is_ok());
        assert!(
            validate_policy_json(&serde_json::json!({
                "compliance": {"level": "local"},
                "keyterms": ["CBT"]
            }))
            .is_ok()
        );
        assert!(validate_policy_json(&serde_json::json!({"qa_flag_threshold": 0.5})).is_ok());
        for invalid in [-0.1, 1.1, 2.0] {
            let error = validate_policy_json(&serde_json::json!({"qa_flag_threshold": invalid}))
                .unwrap_err();
            assert_eq!(error, "qa_flag_threshold must be between 0 and 1");
        }
        assert!(validate_policy_json(&serde_json::Value::Null).is_ok());
    }

    #[tokio::test]
    async fn primary_client_sends_prompt_and_keyterm_guidance() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{
                    "message": {"content": "hello world"},
                    "logprobs": []
                }]
            })))
            .mount(&server)
            .await;
        let transcriber = PrimaryHttpTranscriber::new(server.uri());
        let result = transcriber
            .transcribe(
                AudioInput {
                    bytes: b"not wav",
                    media_type: "audio/wav",
                },
                &TranscribePolicy {
                    prompt: Some("A board meeting about drug safety.".into()),
                    keyterms: Some(vec![
                        KeytermEntry::Group {
                            keys: vec!["CBT".into(), "see BT".into()],
                        },
                        KeytermEntry::Plain("alpha".into()),
                    ]),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(result.utterances[0].text, "hello world");
        assert!(result.warnings.is_empty());

        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        let content = body["messages"][0]["content"].as_array().unwrap();
        let texts: Vec<&str> = content
            .iter()
            .filter_map(|item| item["text"].as_str())
            .collect();
        assert_eq!(texts[0], "Transcribe the audio.");
        assert_eq!(texts[1], "A board meeting about drug safety.");
        assert_eq!(
            texts[2],
            "Use these key terms for guidance: see BT,alpha,CBT"
        );
    }

    #[tokio::test]
    async fn primary_client_truncates_overlong_prompt_on_char_boundary() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{
                    "message": {"content": "ok"},
                    "logprobs": []
                }]
            })))
            .mount(&server)
            .await;
        let long_prompt = "é".repeat(sap_domain::MAX_PROMPT_CHARS + 5);
        PrimaryHttpTranscriber::new(server.uri())
            .transcribe(
                AudioInput {
                    bytes: b"not wav",
                    media_type: "audio/wav",
                },
                &TranscribePolicy {
                    prompt: Some(long_prompt),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        let prompt = body["messages"][0]["content"].as_array().unwrap()[2]["text"]
            .as_str()
            .unwrap();
        assert_eq!(prompt.chars().count(), sap_domain::MAX_PROMPT_CHARS);
        assert_eq!(prompt.len(), sap_domain::MAX_PROMPT_CHARS * 2);
    }

    #[tokio::test]
    async fn secondary_client_reports_unsupported_biasing() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "hello",
                "language": "en",
                "tokens": []
            })))
            .mount(&server)
            .await;
        let transcript = SecondaryHttpTranscriber::new(server.uri())
            .transcribe(
                AudioInput {
                    bytes: b"not wav",
                    media_type: "audio/wav",
                },
                &TranscribePolicy {
                    prompt: Some("scene".into()),
                    keyterms: Some(vec![KeytermEntry::Plain("alpha".into())]),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            transcript.warnings,
            vec![
                "secondary ASR does not support keyterm biasing; keyterms ignored".to_owned(),
                "secondary ASR does not support prompts; prompt ignored".to_owned(),
            ]
        );
        let requests = server.received_requests().await.unwrap();
        assert!(!String::from_utf8_lossy(&requests[0].body).contains("alpha"));
    }

    #[test]
    fn response_language_ignores_auto_and_empty() {
        assert_eq!(response_language("en"), Some("en".into()));
        assert_eq!(response_language(" fr "), Some("fr".into()));
        assert_eq!(response_language("auto"), None);
        assert_eq!(response_language("AUTO"), None);
        assert_eq!(response_language(""), None);
    }

    #[tokio::test]
    async fn maps_auto_language_response_to_none() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .and(header("X-Language", "auto"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "bonjour",
                "language": "auto",
                "tokens": []
            })))
            .mount(&server)
            .await;
        let result = SecondaryHttpTranscriber::new(server.uri())
            .transcribe(
                AudioInput {
                    bytes: b"not wav",
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(result.language, None);
    }

    #[test]
    fn token_word_pieces_join_into_words() {
        let tokens = vec![
            Token {
                text: " W".into(),
                confidence: 1.0,
                start: 0.0,
                end: 0.2,
            },
            Token {
                text: "hen".into(),
                confidence: 1.0,
                start: 0.2,
                end: 0.4,
            },
            Token {
                text: " you".into(),
                confidence: 1.0,
                start: 0.4,
                end: 0.6,
            },
            Token {
                text: ",".into(),
                confidence: 1.0,
                start: 0.6,
                end: 0.7,
            },
        ];
        let words = response_words(&tokens);
        assert_eq!(
            words
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>(),
            vec!["When", "you,"]
        );
        assert_eq!(words[0].end_ms, 400);
    }

    #[test]
    fn whitespace_token_separates_number_words() {
        let tokens = vec![
            Token {
                text: " es".into(),
                confidence: 1.0,
                start: 0.0,
                end: 0.2,
            },
            Token {
                text: " ".into(),
                confidence: 1.0,
                start: 0.2,
                end: 0.3,
            },
            Token {
                text: "8".into(),
                confidence: 1.0,
                start: 0.3,
                end: 0.4,
            },
        ];
        let words = response_words(&tokens);
        assert_eq!(
            words
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>(),
            vec!["es", "8"]
        );
    }

    #[test]
    fn whole_word_tokens_stay_separate() {
        let tokens = vec![
            Token {
                text: " When".into(),
                confidence: 1.0,
                start: 0.0,
                end: 0.2,
            },
            Token {
                text: " you".into(),
                confidence: 1.0,
                start: 0.2,
                end: 0.4,
            },
            Token {
                text: ".".into(),
                confidence: 1.0,
                start: 0.4,
                end: 0.5,
            },
        ];
        let words = response_words(&tokens);
        assert_eq!(
            words
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>(),
            vec!["When", "you."]
        );
    }

    #[tokio::test]
    async fn model_clients_send_configured_bearer_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/diarize"))
            .and(header("Authorization", "Bearer internal-secret"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"turns": []})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/embed"))
            .and(header("Authorization", "Bearer internal-secret"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"embedding": []})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(header("Authorization", "Bearer internal-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "ok"}, "logprobs": []}]
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .and(header("Authorization", "Bearer internal-secret"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": "ok"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/asr/source"))
            .and(header("Authorization", "Bearer internal-secret"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": "ok"})),
            )
            .mount(&server)
            .await;

        let wav = pcm16k_to_wav(&[0; 160]).unwrap();
        let audio = AudioInput {
            bytes: &wav,
            media_type: "audio/wav",
        };
        let policy = TranscribePolicy::default();
        HttpDiarizer::new(server.uri())
            .with_token("internal-secret")
            .diarize(audio, &policy)
            .await
            .unwrap();
        HttpEmbedder::new(server.uri())
            .with_token("internal-secret")
            .embed(audio)
            .await
            .unwrap();
        PrimaryHttpTranscriber::new(server.uri())
            .with_token("internal-secret")
            .transcribe(audio, &policy)
            .await
            .unwrap();
        let secondary = SecondaryHttpTranscriber::new(server.uri()).with_token("internal-secret");
        secondary.transcribe(audio, &policy).await.unwrap();
        secondary
            .transcribe_source("http://example.invalid/audio", &policy)
            .await
            .unwrap();
        TertiaryHttpTranscriber::new(server.uri())
            .with_token("internal-secret")
            .transcribe_source("http://example.invalid/audio", &policy)
            .await
            .unwrap();
    }

    #[test]
    fn resamples_audio_to_16k() {
        let samples: Vec<f32> = (0..4410)
            .map(|index| (index as f32 * 0.05).sin() * 0.5)
            .collect();
        let output = resample_to_16k(samples, 44_100).unwrap();
        assert!(output.len() >= 1600, "len {}", output.len());
        assert!(
            output
                .iter()
                .all(|sample| sample.is_finite() && sample.abs() <= 0.51)
        );
    }

    const WEBM_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/tone.webm");

    type CapturedAudio = std::sync::Arc<std::sync::Mutex<Option<(Vec<u8>, String)>>>;

    struct CapturingTranscriber(CapturedAudio);

    #[async_trait]
    impl Transcriber for CapturingTranscriber {
        async fn transcribe(
            &self,
            audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            *self.0.lock().unwrap() = Some((audio.bytes.to_vec(), audio.media_type.to_owned()));
            Ok(Transcript {
                status: TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 500,
                    text: "hello".into(),
                    speaker: None,
                    words: vec![Word {
                        id: uuid::Uuid::new_v4(),
                        start_ms: 0,
                        end_ms: 500,
                        text: "hello".into(),
                        confidence: None,
                        estimated: false,
                    }],
                    agreement_score: None,
                    flagged_for_review: false,
                    contested_spans: Vec::new(),
                    keyterms: Vec::new(),
                    echo: None,
                    language: None,
                    language_confidence: None,
                    language_source: None,
                }],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            })
        }
    }

    struct CapturingDiarizer(CapturedAudio);

    #[async_trait]
    impl Diarizer for CapturingDiarizer {
        async fn diarize(
            &self,
            audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Vec<DiarizationTurn>, TranscribeError> {
            *self.0.lock().unwrap() = Some((audio.bytes.to_vec(), audio.media_type.to_owned()));
            Ok(vec![DiarizationTurn {
                start_ms: 0,
                end_ms: 500,
                speaker: "speaker_00".into(),
            }])
        }
    }

    #[tokio::test]
    async fn pipeline_shares_decoded_wav_with_transcriber_and_diarizer() {
        let transcriber_seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let diarizer_seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let pipeline = ProcessingPipeline::new(
            Box::new(CapturingTranscriber(transcriber_seen.clone())),
            Some(Box::new(CapturingDiarizer(diarizer_seen.clone()))),
        );
        let transcript = pipeline
            .transcribe(
                AudioInput {
                    bytes: WEBM_FIXTURE,
                    media_type: "audio/webm",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            transcript.utterances[0].speaker.as_ref().unwrap().id,
            "speaker_00"
        );
        let transcriber_audio = transcriber_seen.lock().unwrap().clone().unwrap();
        let diarizer_audio = diarizer_seen.lock().unwrap().clone().unwrap();
        assert_eq!(transcriber_audio, diarizer_audio);
        assert_eq!(transcriber_audio.1, "audio/wav");
        assert!(transcriber_audio.0.starts_with(b"RIFF"));
        let reader = hound::WavReader::new(Cursor::new(&transcriber_audio.0)).unwrap();
        assert_eq!(reader.spec().sample_rate, 16_000);
        assert_eq!(reader.spec().channels, 1);
    }

    #[tokio::test]
    async fn http_diarizer_converts_webm_to_16k_wav() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/diarize"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"turns": []})),
            )
            .mount(&server)
            .await;
        HttpDiarizer::new(server.uri())
            .diarize(
                AudioInput {
                    bytes: WEBM_FIXTURE,
                    media_type: "audio/webm",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let body = &requests[0].body;
        assert!(body.starts_with(b"RIFF"));
        let reader = hound::WavReader::new(Cursor::new(body)).unwrap();
        assert_eq!(reader.spec().sample_rate, 16_000);
        assert_eq!(reader.spec().channels, 1);
    }

    fn wav_at_rate(sample_rate: u32, samples: &[i16]) -> Vec<u8> {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut bytes = Vec::new();
        let mut writer = hound::WavWriter::new(Cursor::new(&mut bytes), spec).unwrap();
        for sample in samples {
            writer.write_sample(*sample).unwrap();
        }
        writer.finalize().unwrap();
        bytes
    }

    #[tokio::test]
    async fn decode_to_wav_borrows_canonical_wav() {
        let wav = pcm16k_to_wav(&[0_i16; 16]).unwrap();
        let decoded = decode_to_wav(&wav, "audio/wav").await.unwrap();
        assert!(matches!(decoded, Cow::Borrowed(_)));
    }

    #[tokio::test]
    async fn decodes_48khz_wav_to_16k_with_correct_duration() {
        let wav = wav_at_rate(48_000, &vec![0_i16; 48_000]);
        let decoded = decode_pcm16k(&wav, "audio/wav").await.unwrap();
        assert!(
            (decoded.len() as i64 - 16_000).abs() <= 100,
            "decoded {} samples",
            decoded.len()
        );
        let duration = audio_duration_ms(&wav, "audio/wav").await.unwrap();
        assert!((duration as i64 - 1000).abs() <= 10, "duration {duration}");
    }

    #[derive(Default)]
    struct MemoryStageStore {
        entries: std::sync::Mutex<std::collections::HashMap<String, Value>>,
    }

    impl MemoryStageStore {
        fn key(stage: &str, stage_index: i64, models: &Value) -> String {
            format!(
                "{stage}:{stage_index}:{}",
                serde_json::to_string(models).unwrap()
            )
        }

        fn len(&self) -> usize {
            self.entries.lock().unwrap().len()
        }
    }

    #[async_trait]
    impl StageStore for MemoryStageStore {
        async fn load_stage(
            &self,
            stage: &str,
            stage_index: i64,
            models: &Value,
        ) -> Result<Option<Value>, TranscribeError> {
            Ok(self
                .entries
                .lock()
                .unwrap()
                .get(&Self::key(stage, stage_index, models))
                .cloned())
        }

        async fn save_stage(
            &self,
            stage: &str,
            stage_index: i64,
            models: &Value,
            result: &Value,
        ) -> Result<(), TranscribeError> {
            self.entries
                .lock()
                .unwrap()
                .insert(Self::key(stage, stage_index, models), result.clone());
            Ok(())
        }
    }

    struct CountingTranscriber {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        fail_at: Option<usize>,
        label: &'static str,
    }

    #[async_trait]
    impl Transcriber for CountingTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail_at == Some(call) {
                return Err(TranscribeError("asr window failed".into()));
            }
            Ok(Transcript {
                status: TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 500,
                    text: format!("{}-{call}", self.label),
                    speaker: None,
                    words: Vec::new(),
                    agreement_score: None,
                    flagged_for_review: false,
                    contested_spans: Vec::new(),
                    keyterms: Vec::new(),
                    echo: None,
                    language: None,
                    language_confidence: None,
                    language_source: None,
                }],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: vec![format!("{} warning", self.label)],
                languages: Vec::new(),
            })
        }

        fn model_identity(&self) -> Value {
            json!({"kind": "counting-asr", "label": self.label})
        }
    }

    struct CountingDiarizer {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        fail_at: Option<usize>,
        label: &'static str,
    }

    #[async_trait]
    impl Diarizer for CountingDiarizer {
        async fn diarize(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Vec<DiarizationTurn>, TranscribeError> {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail_at == Some(call) {
                return Err(TranscribeError("diarization failed".into()));
            }
            Ok(vec![DiarizationTurn {
                start_ms: 0,
                end_ms: 3000,
                speaker: "speaker_00".into(),
            }])
        }

        fn model_identity(&self) -> Value {
            json!({"kind": "counting-diarizer", "label": self.label})
        }
    }

    fn chunked_audio() -> Vec<u8> {
        let second: Vec<i16> = sap_audio::io::generate_speech_like(16_000, 1.0)
            .into_iter()
            .map(|sample| (sample * 32767.0) as i16)
            .collect();
        let samples: Vec<i16> = (0..40_000)
            .map(|index| second[index % second.len()])
            .collect();
        pcm16k_to_wav(&samples).unwrap()
    }

    #[tokio::test]
    async fn chunked_transcriber_resumes_from_first_missing_window() {
        let stages = MemoryStageStore::default();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wav = chunked_audio();
        let audio = AudioInput {
            bytes: &wav,
            media_type: "audio/wav",
        };
        let policy = TranscribePolicy::default();
        let first = ChunkedTranscriber::new(
            Box::new(CountingTranscriber {
                calls: calls.clone(),
                fail_at: Some(1),
                label: "model-a",
            }),
            1000,
        );
        let error = first
            .transcribe_tracked(audio, &policy, Some(&stages))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("asr window failed"));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(stages.len(), 1, "only the first completed window is saved");

        let retry = ChunkedTranscriber::new(
            Box::new(CountingTranscriber {
                calls: calls.clone(),
                fail_at: None,
                label: "model-a",
            }),
            1000,
        );
        let transcript = retry
            .transcribe_tracked(audio, &policy, Some(&stages))
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 4);
        assert_eq!(transcript.utterances.len(), 3);
        assert_eq!(stages.len(), 3);
    }

    #[tokio::test]
    async fn chunked_transcriber_deduplicates_window_warnings() {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wav = chunked_audio();
        let transcript = ChunkedTranscriber::new(
            Box::new(CountingTranscriber {
                calls,
                fail_at: None,
                label: "model-a",
            }),
            1000,
        )
        .transcribe(
            AudioInput {
                bytes: &wav,
                media_type: "audio/wav",
            },
            &TranscribePolicy::default(),
        )
        .await
        .unwrap();
        assert_eq!(transcript.utterances.len(), 3);
        assert_eq!(transcript.warnings, vec!["model-a warning".to_owned()]);
    }

    struct WarningTranscriber {
        warning: &'static str,
    }

    #[async_trait]
    impl Transcriber for WarningTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            Ok(Transcript {
                status: TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 100,
                    text: "hello".into(),
                    speaker: None,
                    words: vec![Word {
                        id: uuid::Uuid::new_v4(),
                        start_ms: 0,
                        end_ms: 100,
                        text: "hello".into(),
                        confidence: Some(0.9),
                        estimated: false,
                    }],
                    agreement_score: None,
                    flagged_for_review: false,
                    contested_spans: Vec::new(),
                    keyterms: Vec::new(),
                    echo: None,
                    language: None,
                    language_confidence: None,
                    language_source: None,
                }],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: vec![self.warning.to_owned()],
                languages: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn rover_propagates_unique_model_warnings() {
        let transcriber = MultiModelTranscriber::new(vec![
            (
                Box::new(WarningTranscriber {
                    warning: "primary warning",
                }),
                1.0,
            ),
            (
                Box::new(WarningTranscriber {
                    warning: "secondary warning",
                }),
                1.0,
            ),
            (
                Box::new(WarningTranscriber {
                    warning: "primary warning",
                }),
                1.0,
            ),
        ]);
        let transcript = transcriber
            .transcribe(
                AudioInput {
                    bytes: b"audio",
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            transcript.warnings,
            vec!["primary warning".to_owned(), "secondary warning".to_owned()]
        );
    }

    #[tokio::test]
    async fn saved_asr_windows_are_invalidated_by_model_changes() {
        let stages = MemoryStageStore::default();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wav = chunked_audio();
        let audio = AudioInput {
            bytes: &wav,
            media_type: "audio/wav",
        };
        let policy = TranscribePolicy::default();
        let first = ChunkedTranscriber::new(
            Box::new(CountingTranscriber {
                calls: calls.clone(),
                fail_at: None,
                label: "model-a",
            }),
            1000,
        );
        first
            .transcribe_tracked(audio, &policy, Some(&stages))
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);

        let other_model = ChunkedTranscriber::new(
            Box::new(CountingTranscriber {
                calls: calls.clone(),
                fail_at: None,
                label: "model-b",
            }),
            1000,
        );
        other_model
            .transcribe_tracked(audio, &policy, Some(&stages))
            .await
            .unwrap();
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            6,
            "changed model identity must not reuse saved windows"
        );
    }

    #[tokio::test]
    async fn diarization_retry_does_not_repeat_asr() {
        let stages = MemoryStageStore::default();
        let asr_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let diarize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wav = chunked_audio();
        let audio = AudioInput {
            bytes: &wav,
            media_type: "audio/wav",
        };
        let policy = TranscribePolicy::default();
        let first = ProcessingPipeline::new(
            Box::new(ChunkedTranscriber::new(
                Box::new(CountingTranscriber {
                    calls: asr_calls.clone(),
                    fail_at: None,
                    label: "model-a",
                }),
                1000,
            )),
            Some(Box::new(CountingDiarizer {
                calls: diarize_calls.clone(),
                fail_at: Some(0),
                label: "diarizer-a",
            })),
        );
        first
            .transcribe_tracked(audio, &policy, Some(&stages))
            .await
            .unwrap_err();
        assert_eq!(asr_calls.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert_eq!(diarize_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            stages.len(),
            3,
            "ASR windows remain saved after diarization failed"
        );

        let retry = ProcessingPipeline::new(
            Box::new(ChunkedTranscriber::new(
                Box::new(CountingTranscriber {
                    calls: asr_calls.clone(),
                    fail_at: None,
                    label: "model-a",
                }),
                1000,
            )),
            Some(Box::new(CountingDiarizer {
                calls: diarize_calls.clone(),
                fail_at: None,
                label: "diarizer-a",
            })),
        );
        let transcript = retry
            .transcribe_tracked(audio, &policy, Some(&stages))
            .await
            .unwrap();
        assert_eq!(
            asr_calls.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "diarization retry must not repeat ASR"
        );
        assert_eq!(diarize_calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(
            transcript.utterances[0].speaker.as_ref().unwrap().id,
            "speaker_00"
        );
        assert_eq!(stages.len(), 4);
    }
    struct StubTranscriber {
        words: Vec<&'static str>,
        language: Option<&'static str>,
        languages: Option<&'static [&'static str]>,
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Transcriber for StubTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let words: Vec<Word> = self
                .words
                .iter()
                .enumerate()
                .map(|(index, text)| Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: index as u64 * 100,
                    end_ms: (index + 1) as u64 * 100,
                    text: (*text).to_owned(),
                    confidence: Some(0.9),
                    estimated: false,
                })
                .collect();
            Ok(Transcript {
                status: TranscriptStatus::Final,
                language: self.language.map(str::to_owned),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: words.len() as u64 * 100,
                    text: self.words.join(" "),
                    speaker: None,
                    words,
                    agreement_score: None,
                    flagged_for_review: false,
                    contested_spans: Vec::new(),
                    keyterms: Vec::new(),
                    echo: None,
                    language: None,
                    language_confidence: None,
                    language_source: None,
                }],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            })
        }

        fn supported_languages(&self) -> Option<&'static [&'static str]> {
            self.languages
        }
    }

    fn stub(
        words: Vec<&'static str>,
        language: Option<&'static str>,
        languages: Option<&'static [&'static str]>,
    ) -> (
        StubTranscriber,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (
            StubTranscriber {
                words,
                language,
                languages,
                calls: calls.clone(),
            },
            calls,
        )
    }

    struct FailingTranscriber;

    #[async_trait::async_trait]
    impl Transcriber for FailingTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            Err(TranscribeError::new("model unavailable"))
        }
    }

    #[tokio::test]
    async fn multi_model_all_empty_hypotheses_succeed_with_no_utterances() {
        let (first, first_calls) = stub(vec![], None, Some(QWEN3_LANGUAGES));
        let (second, second_calls) = stub(vec![], None, Some(WHISPER_LANGUAGES));
        let transcriber =
            MultiModelTranscriber::new(vec![(Box::new(first), 1.0), (Box::new(second), 1.0)]);
        let result = transcriber
            .transcribe(
                AudioInput {
                    bytes: &[],
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(result.status, TranscriptStatus::Final);
        assert!(result.utterances.is_empty());
        assert_eq!(first_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(second_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn multi_model_fails_when_every_model_fails() {
        let transcriber = MultiModelTranscriber::new(vec![
            (Box::new(FailingTranscriber), 1.0),
            (Box::new(FailingTranscriber), 1.0),
        ]);
        let error = transcriber
            .transcribe(
                AudioInput {
                    bytes: &[],
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("all ASR models failed"));
        assert!(error.to_string().contains("model unavailable"));
    }

    fn speech_pcm(seconds: usize) -> Vec<i16> {
        sap_audio::io::generate_speech_like(16_000, seconds as f32)
            .into_iter()
            .map(|sample| (sample * 32767.0) as i16)
            .collect()
    }

    fn silence_pcm(seconds: usize) -> Vec<i16> {
        vec![0; 16_000 * seconds]
    }

    #[tokio::test]
    async fn chunked_transcriber_skips_silence_at_start_middle_and_end() {
        let mut pcm = silence_pcm(1);
        pcm.extend(speech_pcm(1));
        pcm.extend(silence_pcm(1));
        pcm.extend(speech_pcm(1));
        pcm.extend(silence_pcm(1));
        let wav = pcm16k_to_wav(&pcm).unwrap();

        let (first, first_calls) = stub(vec!["hello"], Some("en"), Some(QWEN3_LANGUAGES));
        let (second, second_calls) = stub(vec!["hello"], Some("en"), Some(WHISPER_LANGUAGES));
        let (third, third_calls) = stub(vec!["hello"], Some("en"), Some(PARAKEET_LANGUAGES));
        let multi = MultiModelTranscriber::new(vec![
            (Box::new(first), 1.0),
            (Box::new(second), 0.8),
            (Box::new(third), 0.6),
        ]);
        let result = ChunkedTranscriber::new(Box::new(multi), 1_000)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();

        assert_eq!(result.utterances.len(), 2);
        assert_eq!(result.utterances[0].text, "hello");
        assert_eq!(result.utterances[0].start_ms, 1_000);
        assert_eq!(result.utterances[1].text, "hello");
        assert_eq!(result.utterances[1].start_ms, 3_000);
        for calls in [&first_calls, &second_calls, &third_calls] {
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        }
    }

    #[tokio::test]
    async fn chunked_transcriber_skips_silent_windows_for_single_model() {
        let mut pcm = silence_pcm(1);
        pcm.extend(speech_pcm(1));
        let wav = pcm16k_to_wav(&pcm).unwrap();
        let (inner, calls) = stub(vec!["hello"], Some("en"), Some(QWEN3_LANGUAGES));
        let result = ChunkedTranscriber::new(Box::new(inner), 1_000)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(result.utterances.len(), 1);
        assert_eq!(result.utterances[0].text, "hello");
        assert_eq!(result.utterances[0].start_ms, 1_000);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn clients_declare_supported_languages() {
        assert_eq!(
            PrimaryHttpTranscriber::new("http://example.test").supported_languages(),
            Some(QWEN3_LANGUAGES)
        );
        assert_eq!(
            SecondaryHttpTranscriber::new("http://example.test").supported_languages(),
            Some(WHISPER_LANGUAGES)
        );
        assert_eq!(
            TertiaryHttpTranscriber::new("http://example.test").supported_languages(),
            Some(PARAKEET_LANGUAGES)
        );
    }

    #[test]
    fn wrappers_forward_supported_languages() {
        let (inner, _) = stub(vec!["hello"], Some("en"), Some(QWEN3_LANGUAGES));
        let chunked = ChunkedTranscriber::new(Box::new(inner), 1000);
        assert_eq!(chunked.supported_languages(), Some(QWEN3_LANGUAGES));
        let (inner, _) = stub(vec!["hello"], Some("en"), Some(QWEN3_LANGUAGES));
        let pipeline = ProcessingPipeline::new(Box::new(inner), None);
        assert_eq!(pipeline.supported_languages(), Some(QWEN3_LANGUAGES));
    }

    #[tokio::test]
    async fn unsupported_model_is_not_called_for_requested_language() {
        let (qwen, qwen_calls) = stub(vec!["你好"], Some("zh"), Some(QWEN3_LANGUAGES));
        let (parakeet, parakeet_calls) =
            stub(vec!["Watching"], Some("en"), Some(PARAKEET_LANGUAGES));
        let transcriber =
            MultiModelTranscriber::new(vec![(Box::new(qwen), 1.0), (Box::new(parakeet), 1.0)]);
        let result = transcriber
            .transcribe(
                AudioInput {
                    bytes: &[],
                    media_type: "audio/wav",
                },
                &TranscribePolicy {
                    language: Some("zh-CN".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(result.language.as_deref(), Some("zh"));
        assert_eq!(result.utterances[0].text, "你好");
        assert_eq!(qwen_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(parakeet_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn multi_model_does_not_mix_wrong_language_hypotheses() {
        let (qwen, _) = stub(vec!["我今天感觉很焦虑"], Some("zh"), Some(QWEN3_LANGUAGES));
        let (whisper, _) = stub(
            vec!["我今天感觉很焦虑"],
            Some("zh"),
            Some(WHISPER_LANGUAGES),
        );
        let (parakeet, _) = stub(vec!["Watching", "tender"], None, Some(PARAKEET_LANGUAGES));
        let transcriber = MultiModelTranscriber::new(vec![
            (Box::new(qwen), 1.0),
            (Box::new(whisper), 0.8),
            (Box::new(parakeet), 1.0),
        ]);
        let result = transcriber
            .transcribe(
                AudioInput {
                    bytes: &[],
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(result.language.as_deref(), Some("zh"));
        assert_eq!(result.utterances[0].text, "我今天感觉很焦虑");
    }

    #[tokio::test]
    async fn multi_model_applies_global_and_request_thresholds() {
        let build = || {
            let (first, _) = stub(vec!["hello"], Some("en"), Some(QWEN3_LANGUAGES));
            let (second, _) = stub(vec!["hello", "extra"], Some("en"), Some(WHISPER_LANGUAGES));
            let (third, _) = stub(vec!["hello"], Some("en"), Some(PARAKEET_LANGUAGES));
            MultiModelTranscriber::new(vec![
                (Box::new(first), 1.0),
                (Box::new(second), 1.0),
                (Box::new(third), 1.0),
            ])
        };
        let audio = AudioInput {
            bytes: &[],
            media_type: "audio/wav",
        };
        let default = build()
            .transcribe(audio, &TranscribePolicy::default())
            .await
            .unwrap();
        assert!(default.utterances[0].flagged_for_review);

        let lenient = build()
            .with_qa_flag_threshold(0.5)
            .transcribe(audio, &TranscribePolicy::default())
            .await
            .unwrap();
        assert!(!lenient.utterances[0].flagged_for_review);

        let strict_policy = TranscribePolicy {
            qa_flag_threshold: Some(0.9),
            ..Default::default()
        };
        let strict = build()
            .with_qa_flag_threshold(0.5)
            .transcribe(audio, &strict_policy)
            .await
            .unwrap();
        assert!(strict.utterances[0].flagged_for_review);

        let invalid = TranscribePolicy {
            qa_flag_threshold: Some(1.5),
            ..Default::default()
        };
        assert!(build().transcribe(audio, &invalid).await.is_err());
    }

    #[tokio::test]
    async fn multi_model_with_one_surviving_model_is_unscored() {
        let (first, _) = stub(vec!["hello"], Some("en"), Some(QWEN3_LANGUAGES));
        let transcriber = MultiModelTranscriber::new(vec![
            (Box::new(first), 1.0),
            (Box::new(FailingTranscriber), 1.0),
        ]);
        let result = transcriber
            .transcribe(
                AudioInput {
                    bytes: &[],
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(result.utterances[0].agreement_score, None);
        assert!(!result.utterances[0].flagged_for_review);
    }
}
