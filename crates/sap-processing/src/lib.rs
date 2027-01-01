//! Shared speech processing operations used by live and asynchronous callers.

pub mod aligner;
mod correction;
pub mod diarization;
pub mod echo;
pub mod expected_languages;
pub mod filler;
pub mod find_replace;
pub mod invented;
pub mod keyterms;
pub mod model_assets;
mod modes;
pub mod name_replace;
pub mod postprocess;
mod provenance;
pub mod qa;
pub mod rewrite;
mod rover;
mod speech_check;
pub mod text;

pub use aligner::{
    AlignedTiming, AlignedTranscriber, Aligner, AlignerRouter, apply_alignment,
    normalize_word_times,
};
pub use correction::diff_fast_vs_accurate;
pub use echo::{EchoConfig, EchoReport, mark_echo_utterances};
pub use expected_languages::{
    DEFAULT_EXPECTED_LANGUAGES_REVIEW_THRESHOLD, ExpectedLanguagesMode, ExpectedLanguagesSupport,
    KNOWN_LANGUAGE_CODES, MAX_EXPECTED_LANGUAGES, MAX_LANGUAGE_CODE_CHARS,
    PICK_EXPECTED_LANGUAGES_REVIEW_THRESHOLD, apply_language_review_flag, canonical_language_list,
    expected_languages_support, merge_language_evidence, normalize_expected_languages,
    normalize_language_code, validate_expected_languages,
};
pub use filler::{CROSS_LINGUAL_DEFAULT, FillerDeletion, filler_words, remove_fillers};
pub use find_replace::{apply_find_replace, process_text};
pub use invented::{FilteredTranscriber, filter_transcript, is_prompt_echo, prompt_echo_terms};
pub use keyterms::{
    KeytermLimits, KeytermSoundsLike, PARAKEET_MAX_SOUNDS_LIKE, PARAKEET_MAX_TERM_BYTES,
    PARAKEET_MAX_TERMS, annotate_keyterms, detect_keyterm_matches, expand_keyterms, keyterm_limits,
    keyterm_sounds_like,
};
pub use model_assets::prepare_model_assets;
pub use modes::{MergedRequest, ModeBundle, merge, resolve_policy};
pub use name_replace::{ResolvedSpeaker, replace_names_in_transcript, replace_names_in_utterances};
pub use postprocess::{
    postprocess_transcript, postprocess_with, postprocess_with_filler, process_utterance,
};
pub use provenance::{ModelInfo, ensure_model_provenance, merge_model_provenance};
pub use qa::{
    ConfidenceCalibration, ConfidenceCalibrationOverride, ConfidenceConfig, SingleModelReview,
    score_single_model_utterance,
};
pub use rewrite::{TextEdit, apply_text_edits, apply_utterance_edits, remap_offset};
pub use rover::{
    PARAKEET_LANGUAGES, QWEN3_LANGUAGES, WHISPER_LANGUAGES, WeightedHypothesis, rover_vote,
    rover_vote_hypotheses, rover_vote_hypotheses_with_review, rover_vote_hypotheses_with_threshold,
};
pub use sap_audio::loudness::{LoudnessConfig, LoudnessSpeechDetector};
pub use speech_check::{
    ABSOLUTE_SILENCE_DB, PcmSpeech, check_pcm_speech, is_below_silence_floor, is_stock_phrase,
    mark_uncertain, pcm_level_db,
};

use rover::{language_supported, normalize_language};

mod benchmark;
mod compliance;
mod pipeline;
mod registry;
mod speaker_match;
mod stages;
mod telemetry;
mod weights;

pub mod batching;
pub use batching::{
    AsrSegment, BatchConfig, BatchMetrics, DEFAULT_BATCH_SIZE, DEFAULT_BATCH_WAIT_MS,
    DEFAULT_LENGTH_BUCKET_MS, DEFAULT_MAX_PARALLEL_SEGMENTS, DEFAULT_MAX_QUEUED_BYTES,
    OOM_ERROR_MARKER, is_out_of_memory_error,
};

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
    AlignerStage, AsrStage, BackendFactory, BackendOptions, BackendRegistry, BoundAligner,
    BoundAsr, BoundDiarizer, ClusteringStage, DiarizationPipeline, DiarizationStage,
    FaultIsolatedTranscriber, SegmentationStage, SidecarBackendFactory, SpeakerEmbeddingStage,
    SpeechSegment, StageIdentity,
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
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::io::Cursor;
use std::pin::Pin;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use sap_audio::loudness::StreamingLoudnessDetector;
use sap_audio::vad::StreamingVadDetector;
use sap_domain::{
    ContestedSpan, FindReplaceEntry, KeytermEntry, LanguageSource, MAX_CHANNEL_SPEAKERS,
    ModelProvenance, ModelPurpose, ModelStatus, Speaker, SpeechDisagreementRange, Transcript,
    TranscriptStatus, Utterance, Word, validate_find_replace, validate_keyterms, validate_prompt,
    validate_speaker_ids, validate_speaker_labels,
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
    /// Languages the speaker may use when no single `language` is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_languages: Option<Vec<String>>,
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
    /// Whether to run optional forced word alignment for estimated word timings.
    #[serde(default = "default_true")]
    pub align_words: bool,
    /// Bounded untrusted hints assembled by the worker; never authoritative text.
    #[serde(default, skip_deserializing)]
    pub hints: Vec<String>,
    /// Agreement threshold below which consensus utterances are flagged for review.
    #[serde(default)]
    pub qa_flag_threshold: Option<f64>,
    /// Effective compliance constraints for this request, resolved by the API.
    #[serde(default)]
    pub compliance: Option<ComplianceRequirements>,
    /// Internal owner/tenant key used only to partition worker batches.
    #[serde(skip)]
    pub batch_isolation_key: Option<String>,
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
            expected_languages: None,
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
            align_words: true,
            hints: Vec::new(),
            compliance: None,
            batch_isolation_key: None,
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
        validate_expected_languages(self.expected_languages.as_deref())?;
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

    /// Normalizes and deduplicates `expected_languages` in place.
    ///
    /// # Errors
    ///
    /// Returns the validation message for invalid or unknown codes.
    pub fn normalize_expected_languages(&mut self) -> Result<(), String> {
        if let Some(languages) = &self.expected_languages {
            self.expected_languages =
                Some(expected_languages::normalize_expected_languages(languages)?);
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

    /// Returns the expected language list when no single `language` hint takes precedence.
    #[must_use]
    pub fn effective_expected_languages(&self) -> Option<&[String]> {
        if self
            .language
            .as_deref()
            .is_some_and(|language| !language.trim().is_empty())
        {
            return None;
        }
        self.expected_languages
            .as_deref()
            .filter(|languages| !languages.is_empty())
    }

    /// Whether this policy restricts automatic language detection to `expected_languages`.
    #[must_use]
    pub fn has_expected_languages(&self) -> bool {
        self.effective_expected_languages().is_some()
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

/// Validates a raw JSON processing policy and canonicalizes `expected_languages` in place.
///
/// # Errors
///
/// Returns the same validation message as [`validate_policy_json`].
pub fn normalize_policy_json(policy: &mut serde_json::Value) -> Result<(), String> {
    validate_policy_json(policy)?;
    let Some(object) = policy.as_object_mut() else {
        return Ok(());
    };
    let Some(serde_json::Value::Array(items)) = object.get("expected_languages") else {
        return Ok(());
    };
    let raw: Vec<String> = items
        .iter()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect();
    let normalized = expected_languages::normalize_expected_languages(&raw)?;
    object.insert(
        "expected_languages".into(),
        serde_json::Value::Array(
            normalized
                .into_iter()
                .map(serde_json::Value::String)
                .collect(),
        ),
    );
    Ok(())
}

/// Returns the warning appended when a model or streaming path ignores `expected_languages`.
#[must_use]
pub fn expected_languages_ignored_warning(
    model: &str,
    policy: &TranscribePolicy,
) -> Option<String> {
    policy
        .has_expected_languages()
        .then(|| format!("{model} does not support expected_languages; expected_languages ignored"))
}

/// Returns the warning appended when a model ignores requested keyterms.
#[must_use]
pub fn keyterm_ignored_warning(model: &str, policy: &TranscribePolicy) -> Option<String> {
    policy
        .has_keyterms()
        .then(|| format!("{model} does not support keyterm biasing; keyterms ignored"))
}

/// Returns the warning appended when a model ignores a requested prompt.
#[must_use]
pub fn prompt_ignored_warning(model: &str, policy: &TranscribePolicy) -> Option<String> {
    policy
        .has_prompt()
        .then(|| format!("{model} does not support prompts; prompt ignored"))
}

/// Appends ignored keyterm/prompt warnings without duplicating existing ones.
pub fn append_keyterm_and_prompt_ignored_warnings(
    transcript: &mut Transcript,
    model: &str,
    policy: &TranscribePolicy,
) {
    for warning in [
        keyterm_ignored_warning(model, policy),
        prompt_ignored_warning(model, policy),
    ]
    .into_iter()
    .flatten()
    {
        if !transcript.warnings.contains(&warning) {
            transcript.warnings.push(warning);
        }
    }
}

fn unsupported_biasing_warnings(model: &str, policy: &TranscribePolicy) -> Vec<String> {
    let mut warnings = Vec::new();
    if let Some(warning) = keyterm_ignored_warning(model, policy) {
        warnings.push(warning);
    }
    if let Some(warning) = prompt_ignored_warning(model, policy) {
        warnings.push(warning);
    }
    if let Some(warning) = expected_languages_ignored_warning(model, policy) {
        warnings.push(warning);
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

    /// Produces a transcript while splitting speech at diarized speaker boundaries.
    /// Transcribes several independent clips, returning one result per input in order.
    ///
    /// Implementations that support model-level batching override this method.
    /// Per-clip failures must stay in their own result slot.
    async fn transcribe_batch(
        &self,
        clips: &[AudioInput<'_>],
        policy: &TranscribePolicy,
    ) -> Vec<Result<Transcript, TranscribeError>> {
        let mut results = Vec::with_capacity(clips.len());
        for clip in clips {
            results.push(self.transcribe(*clip, policy).await);
        }
        results
    }

    async fn transcribe_with_boundaries(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
        speaker_boundaries_ms: &[u64],
    ) -> Result<Transcript, TranscribeError> {
        let _ = speaker_boundaries_ms;
        self.transcribe_tracked(audio, policy, stages).await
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

    /// Whether this implementation can decode encoded audio from a streaming reader.
    fn supports_reader(&self) -> bool {
        false
    }

    /// Transcribes encoded audio read incrementally from `reader`.
    ///
    /// # Errors
    ///
    /// Returns an error when streaming input is unsupported or decoding/transcription fails.
    async fn transcribe_reader(
        &self,
        _reader: Box<dyn tokio::io::AsyncRead + Unpin + Send>,
        _media_type: &str,
        _policy: &TranscribePolicy,
        _stages: Option<&dyn StageStore>,
    ) -> Result<Transcript, TranscribeError> {
        Err(TranscribeError::new(
            "transcriber does not support streaming input",
        ))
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

/// Minimum audio duration grouped into one language detection chunk.
pub(crate) const MIN_DETECTION_CHUNK_MS: u64 = 3_000;
/// Maximum audio duration in one detection chunk before splitting.
pub(crate) const MAX_DETECTION_CHUNK_MS: u64 = 10_000;
/// Maximum silence gap allowed when joining or grouping speech chunks.
pub(crate) const MAX_SEGMENT_GAP_MS: u64 = 1_000;
const QUIET_CUT_WINDOW_MS: u64 = 160;
const QUIET_SEARCH_MS: u64 = 4_000;
const OVERLAP_MAX_MS: u64 = 2_000;
const QUIET_RELATIVE_RATIO: f64 = 0.15;
const QUIET_ABSOLUTE_RMS: f64 = 0.01;
const SEGMENTATION_VERSION: u64 = 5;
const ASR_SEGMENT_STAGE: &str = "asr_segment";

const fn samples_to_ms(samples: u64) -> u64 {
    samples.saturating_mul(1000) / 16_000
}

const fn ms_to_samples(ms: u64) -> u64 {
    ms.saturating_mul(16)
}

fn seconds_to_sample(seconds: f64) -> u64 {
    (seconds * 16_000.0).round().max(0.0) as u64
}

struct DetectionChunk {
    start_ms: u64,
    end_ms: u64,
    pcm: Vec<i16>,
}

struct ChunkRange {
    start_sample: u64,
    end_sample: u64,
    pauses: Vec<(u64, u64)>,
}

/// Streaming speech detector and chunk builder with bounded audio buffering.
struct SpeechSegmenter {
    vad: StreamingVadDetector,
    max_chunk_samples: u64,
    min_chunk_samples: u64,
    overlap_samples: u64,
    max_gap_samples: u64,
    boundaries: Vec<u64>,
    buffer: Vec<i16>,
    buffer_start_sample: u64,
    stream_samples: u64,
    active_emitted_until: u64,
    current: Option<ChunkRange>,
}

impl SpeechSegmenter {
    fn new(max_chunk_ms: u64, speaker_boundaries_ms: &[u64]) -> Self {
        let max_chunk_ms = max_chunk_ms.max(1);
        let max_chunk_samples = ms_to_samples(max_chunk_ms);
        let min_chunk_samples = ms_to_samples(MIN_DETECTION_CHUNK_MS.min(max_chunk_ms));
        let overlap_samples = ms_to_samples(OVERLAP_MAX_MS).min(max_chunk_samples / 4);
        let mut boundaries: Vec<u64> = speaker_boundaries_ms
            .iter()
            .map(|boundary| ms_to_samples(*boundary))
            .filter(|boundary| *boundary > 0)
            .collect();
        boundaries.sort_unstable();
        boundaries.dedup();
        Self {
            vad: StreamingVadDetector::new(),
            max_chunk_samples,
            min_chunk_samples,
            overlap_samples,
            max_gap_samples: ms_to_samples(MAX_SEGMENT_GAP_MS),
            boundaries,
            buffer: Vec::new(),
            buffer_start_sample: 0,
            stream_samples: 0,
            active_emitted_until: 0,
            current: None,
        }
    }

    fn push(&mut self, samples: &[i16]) -> Vec<DetectionChunk> {
        if samples.is_empty() {
            return Vec::new();
        }
        self.buffer.extend_from_slice(samples);
        self.stream_samples = self.stream_samples.saturating_add(samples.len() as u64);
        let floats: Vec<f32> = samples
            .iter()
            .map(|sample| f32::from(*sample) / 32768.0)
            .collect();
        let mut out = Vec::new();
        for segment in self.vad.push(&floats) {
            self.add_vad_segment(segment, &mut out);
        }
        self.flush_active(&mut out);
        if let Some(current) = &self.current
            && !self.vad.in_speech()
            && self.vad.pending_speech_start_seconds().is_none()
            && self.stream_samples.saturating_sub(current.end_sample) >= self.max_gap_samples
        {
            self.emit_current(&mut out);
        }
        self.trim_buffer();
        out
    }

    fn finish(mut self) -> Vec<DetectionChunk> {
        let mut out = Vec::new();
        let vad = std::mem::replace(&mut self.vad, StreamingVadDetector::new());
        for segment in vad.finish() {
            self.add_vad_segment(segment, &mut out);
        }
        self.emit_current(&mut out);
        out
    }

    #[cfg(test)]
    fn buffered_samples(&self) -> usize {
        self.buffer.len()
    }

    fn add_vad_segment(
        &mut self,
        segment: sap_audio::vad::SpeechSegment,
        out: &mut Vec<DetectionChunk>,
    ) {
        let start = seconds_to_sample(segment.start).max(self.active_emitted_until);
        let end = seconds_to_sample(segment.end).min(self.stream_samples);
        self.active_emitted_until = 0;
        if end > start {
            self.add_span(start, end, out);
        }
    }

    fn add_span(&mut self, start: u64, end: u64, out: &mut Vec<DetectionChunk>) {
        let mut cursor = start;
        let mut break_before = self.is_boundary(cursor);
        let mut index = self
            .boundaries
            .partition_point(|boundary| *boundary <= cursor);
        while index < self.boundaries.len() {
            let boundary = self.boundaries[index];
            if boundary >= end {
                break;
            }
            self.add_piece(cursor, boundary, break_before, out);
            cursor = boundary;
            break_before = true;
            index += 1;
        }
        self.add_piece(cursor, end, break_before, out);
    }

    fn flush_active(&mut self, out: &mut Vec<DetectionChunk>) {
        if !self.vad.in_speech() {
            return;
        }
        let Some(active_start) = self.vad.speech_start_seconds() else {
            return;
        };
        let Some(active_end) = self.vad.active_speech_end_seconds() else {
            return;
        };
        let start = seconds_to_sample(active_start)
            .min(self.stream_samples)
            .max(self.active_emitted_until);
        let end = seconds_to_sample(active_end).min(self.stream_samples);
        if start < end {
            self.add_span(start, end, out);
            self.active_emitted_until = end;
        }
    }

    fn add_piece(
        &mut self,
        start: u64,
        end: u64,
        break_before: bool,
        out: &mut Vec<DetectionChunk>,
    ) {
        if end <= start {
            return;
        }
        let cursor = start;
        loop {
            if let Some(current) = &self.current {
                let gap = cursor.saturating_sub(current.end_sample);
                if break_before || gap > self.max_gap_samples {
                    self.emit_current(out);
                } else {
                    let start_sample = current.start_sample;
                    let old_end = current.end_sample;
                    let prospective = end.saturating_sub(start_sample);
                    if prospective <= self.max_chunk_samples {
                        if gap > 0
                            && let Some(current) = &mut self.current
                        {
                            current.pauses.push((old_end, cursor));
                        }
                        if let Some(current) = &mut self.current {
                            current.end_sample = end;
                        }
                        if self.current.as_ref().is_some_and(|current| {
                            current.end_sample.saturating_sub(current.start_sample)
                                >= self.max_chunk_samples
                        }) {
                            self.trim_full_chunk(out);
                        }
                        return;
                    }
                    let max_cut = start_sample.saturating_add(self.max_chunk_samples);
                    if gap > 0 {
                        let midpoint = old_end.saturating_add(gap / 2).min(max_cut);
                        let min_left = start_sample.saturating_add(self.min_chunk_samples);
                        if midpoint >= min_left && midpoint > start_sample {
                            let pauses: Vec<(u64, u64)> = self
                                .current
                                .as_ref()
                                .map(|current| {
                                    current
                                        .pauses
                                        .iter()
                                        .copied()
                                        .filter(|&(pause_start, _)| pause_start > midpoint)
                                        .collect()
                                })
                                .unwrap_or_default();
                            self.emit_range(start_sample, midpoint, out);
                            self.current = Some(ChunkRange {
                                start_sample: midpoint,
                                end_sample: end,
                                pauses,
                            });
                            if self.current.as_ref().is_some_and(|current| {
                                current.end_sample.saturating_sub(current.start_sample)
                                    >= self.max_chunk_samples
                            }) {
                                self.trim_full_chunk(out);
                            }
                            return;
                        }
                    }
                    if self.cut_current_at_pause(out, max_cut) {
                        continue;
                    }
                    if gap > 0 {
                        self.emit_current(out);
                        continue;
                    }
                    if let Some(current) = &mut self.current {
                        current.end_sample = end;
                    }
                    self.trim_full_chunk(out);
                    return;
                }
            }
            if self.current.is_none() {
                self.current = Some(ChunkRange {
                    start_sample: cursor,
                    end_sample: end,
                    pauses: Vec::new(),
                });
                if self.current.as_ref().is_some_and(|current| {
                    current.end_sample.saturating_sub(current.start_sample)
                        >= self.max_chunk_samples
                }) {
                    self.trim_full_chunk(out);
                }
                return;
            }
        }
    }

    fn cut_current_at_pause(&mut self, out: &mut Vec<DetectionChunk>, max_cut: u64) -> bool {
        let Some(current) = self.current.as_ref() else {
            return false;
        };
        let min_left = current.start_sample.saturating_add(self.min_chunk_samples);
        let limit = max_cut.min(current.end_sample);
        let cut = current
            .pauses
            .iter()
            .rev()
            .find_map(|&(pause_start, pause_end)| {
                let midpoint =
                    pause_start.saturating_add(pause_end.saturating_sub(pause_start) / 2);
                (midpoint >= min_left && midpoint <= limit).then_some(midpoint)
            });
        let Some(cut) = cut else {
            return false;
        };
        let start = current.start_sample;
        let end = current.end_sample;
        if cut <= start || cut >= end {
            return false;
        }
        let pauses: Vec<(u64, u64)> = current
            .pauses
            .iter()
            .copied()
            .filter(|&(pause_start, _)| pause_start > cut)
            .collect();
        self.emit_range(start, cut, out);
        self.current = Some(ChunkRange {
            start_sample: cut,
            end_sample: end,
            pauses,
        });
        true
    }

    fn find_quiet_cut(&self, start: u64, limit: u64) -> Option<u64> {
        let window = ms_to_samples(QUIET_CUT_WINDOW_MS);
        if window == 0 {
            return None;
        }
        let available_end = limit.min(self.stream_samples);
        if available_end <= start.saturating_add(window) {
            return None;
        }
        let min_cut_start = start.saturating_add(self.min_chunk_samples);
        let search_lo = limit
            .saturating_sub(ms_to_samples(QUIET_SEARCH_MS))
            .max(min_cut_start);
        let window_hi = available_end.saturating_sub(window);
        if search_lo > window_hi {
            return None;
        }
        let abs_to_index = |sample: u64| -> Option<usize> {
            if sample < self.buffer_start_sample {
                return None;
            }
            let index = usize::try_from(sample - self.buffer_start_sample).ok()?;
            (index <= self.buffer.len()).then_some(index)
        };
        let range_start = abs_to_index(start)?;
        let range_end = abs_to_index(available_end)?.min(self.buffer.len());
        if range_start >= range_end {
            return None;
        }
        let mut prefix = Vec::with_capacity(range_end - range_start + 1);
        prefix.push(0.0_f64);
        for sample in &self.buffer[range_start..range_end] {
            let value = f64::from(*sample) / 32768.0;
            prefix.push(prefix.last().copied().unwrap_or(0.0) + value * value);
        }
        let avg_rms = (prefix[prefix.len() - 1] / (range_end - range_start).max(1) as f64).sqrt();
        if avg_rms <= 0.0 {
            return None;
        }
        let window_len = usize::try_from(window).ok()?;
        let step = 16_u64;
        let mut best: Option<(f64, u64)> = None;
        let mut window_start = search_lo;
        while window_start <= window_hi {
            let Some(begin) = abs_to_index(window_start) else {
                break;
            };
            let local = begin.saturating_sub(range_start);
            let Some(local_end) = local.checked_add(window_len) else {
                break;
            };
            if local_end >= prefix.len() {
                break;
            }
            let rms = ((prefix[local_end] - prefix[local]) / window as f64).sqrt();
            if best.is_none_or(|(best_rms, _)| rms < best_rms) {
                best = Some((rms, window_start));
            }
            window_start = window_start.saturating_add(step);
        }
        let (min_rms, quiet_start) = best?;
        let quiet = min_rms <= avg_rms * QUIET_RELATIVE_RATIO || min_rms <= QUIET_ABSOLUTE_RMS;
        if !quiet {
            return None;
        }
        let cut = quiet_start.saturating_add(window / 2);
        (cut > start && cut <= limit).then_some(cut)
    }

    fn trim_full_chunk(&mut self, out: &mut Vec<DetectionChunk>) {
        loop {
            let Some(current) = self.current.as_ref() else {
                return;
            };
            let span = current.end_sample.saturating_sub(current.start_sample);
            if span < self.max_chunk_samples {
                return;
            }
            let start = current.start_sample;
            let end = current.end_sample;
            let limit = start.saturating_add(self.max_chunk_samples);
            if self.cut_current_at_pause(out, limit) {
                continue;
            }
            if let Some(cut) = self.find_quiet_cut(start, limit)
                && cut > start
                && cut < end
            {
                let pauses: Vec<(u64, u64)> = self
                    .current
                    .as_ref()
                    .map(|current| {
                        current
                            .pauses
                            .iter()
                            .copied()
                            .filter(|&(pause_start, _)| pause_start > cut)
                            .collect()
                    })
                    .unwrap_or_default();
                self.emit_range(start, cut, out);
                self.current = Some(ChunkRange {
                    start_sample: cut,
                    end_sample: end,
                    pauses,
                });
                continue;
            }
            let cut = limit.min(end);
            if cut <= start {
                return;
            }
            let overlap = self.overlap_samples;
            let remainder_start = cut
                .saturating_sub(overlap)
                .max(start.saturating_add(1))
                .min(end);
            let pauses: Vec<(u64, u64)> = self
                .current
                .as_ref()
                .map(|current| {
                    current
                        .pauses
                        .iter()
                        .copied()
                        .filter(|&(pause_start, _)| pause_start > remainder_start)
                        .collect()
                })
                .unwrap_or_default();
            self.emit_range(start, cut, out);
            if end > remainder_start {
                self.current = Some(ChunkRange {
                    start_sample: remainder_start,
                    end_sample: end,
                    pauses,
                });
            } else {
                self.current = None;
                return;
            }
        }
    }

    fn emit_current(&mut self, out: &mut Vec<DetectionChunk>) {
        let Some(current) = self.current.take() else {
            return;
        };
        self.emit_range(current.start_sample, current.end_sample, out);
    }

    fn emit_range(&self, start_sample: u64, end_sample: u64, out: &mut Vec<DetectionChunk>) {
        if end_sample <= start_sample {
            return;
        }
        let start = start_sample.saturating_sub(self.buffer_start_sample);
        let end = end_sample.saturating_sub(self.buffer_start_sample);
        let start = usize::try_from(start)
            .unwrap_or(usize::MAX)
            .min(self.buffer.len());
        let end = usize::try_from(end)
            .unwrap_or(usize::MAX)
            .min(self.buffer.len());
        if end <= start {
            return;
        }
        out.push(DetectionChunk {
            start_ms: samples_to_ms(start_sample),
            end_ms: samples_to_ms(end_sample),
            pcm: self.buffer[start..end].to_vec(),
        });
    }

    fn trim_buffer(&mut self) {
        let keep = if let Some(current) = &self.current {
            current.start_sample
        } else if self.vad.in_speech() {
            let active_start = self
                .vad
                .speech_start_seconds()
                .map_or(self.stream_samples, seconds_to_sample);
            active_start.max(self.active_emitted_until)
        } else if let Some(pending) = self.vad.pending_speech_start_seconds() {
            seconds_to_sample(pending)
        } else {
            self.stream_samples
        };
        let keep = keep.min(self.stream_samples);
        let drop = keep.saturating_sub(self.buffer_start_sample);
        if drop == 0 {
            return;
        }
        let drop = usize::try_from(drop)
            .unwrap_or(usize::MAX)
            .min(self.buffer.len());
        self.buffer.drain(..drop);
        self.buffer_start_sample = self.buffer_start_sample.saturating_add(drop as u64);
    }

    fn is_boundary(&self, sample: u64) -> bool {
        self.boundaries.binary_search(&sample).is_ok()
    }
}

fn boundary_identity(boundaries_ms: &[u64]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for boundary in boundaries_ms {
        hasher.update(boundary.to_le_bytes());
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Splits audio into speech detection chunks and invokes a transcriber per chunk.
///
/// Speech is found with the earshot VAD and supplemented by the loudness second
/// check over regions earshot did not cover, then split at speaker boundaries
/// when supplied. Each 3-10 second detection chunk is saved as an `asr_segment`
/// result, then neighbours in the same language are joined into utterances up
/// to `window_ms` (30 seconds by default).
pub struct ChunkedTranscriber {
    inner: Arc<dyn Transcriber>,
    window_ms: u64,
    second_check: LoudnessConfig,
    filter_invented_text: bool,
    batch: BatchConfig,
    coordinator: OnceLock<Arc<crate::batching::BatchCoordinator>>,
    peak_in_flight_bytes: Arc<AtomicUsize>,
}

type SegmentFuture<'a> =
    Pin<Box<dyn Future<Output = (i64, usize, Result<Transcript, TranscribeError>)> + Send + 'a>>;

struct SegmentRunner<'a> {
    inner_models: Vec<ModelInfo>,
    coordinator: Arc<crate::batching::BatchCoordinator>,
    recording_id: u64,
    policy: &'a TranscribePolicy,
    stages: Option<&'a dyn StageStore>,
    models: Value,
    max_in_flight: usize,
    max_in_flight_bytes: usize,
    in_flight_bytes: usize,
    peak_in_flight_bytes: Arc<AtomicUsize>,
    inflight: FuturesUnordered<SegmentFuture<'a>>,
    parts: BTreeMap<i64, Transcript>,
    first_error: Option<TranscribeError>,
}

impl<'a> SegmentRunner<'a> {
    async fn push(&mut self, segment: AsrSegment) {
        if self.first_error.is_some() {
            return;
        }
        let AsrSegment {
            index,
            start_ms,
            end_ms: _,
            pcm,
        } = segment;
        if let Some(stages) = self.stages {
            match stages.load_stage("asr_window", index, &self.models).await {
                Ok(Some(value)) => match serde_json::from_value::<Transcript>(value) {
                    Ok(part) => {
                        self.parts.insert(index, part);
                        return;
                    }
                    Err(error) => {
                        self.first_error = Some(TranscribeError(format!(
                            "invalid saved ASR window result: {error}"
                        )));
                        return;
                    }
                },
                Ok(None) => {}
                Err(error) => {
                    self.first_error = Some(error);
                    return;
                }
            }
        }
        let estimated_wav_len = pcm.len().saturating_mul(2).saturating_add(64);
        while self.inflight.len() >= self.max_in_flight
            || (!self.inflight.is_empty()
                && self.in_flight_bytes.saturating_add(estimated_wav_len)
                    > self.max_in_flight_bytes)
        {
            self.complete_next().await;
            if self.first_error.is_some() {
                return;
            }
        }
        let duration_ms = u64::try_from(pcm.len() * 1000 / 16_000).unwrap_or(0);
        let wav = match pcm16k_to_wav(&pcm) {
            Ok(wav) => wav,
            Err(error) => {
                self.first_error = Some(error);
                return;
            }
        };
        drop(pcm);
        let wav_len = wav.len();
        let coordinator = self.coordinator.clone();
        let recording_id = self.recording_id;
        let policy = self.policy;
        let stages = self.stages;
        let models = self.models.clone();
        let future: SegmentFuture<'a> = Box::pin(async move {
            let result = submit_segment(
                coordinator,
                recording_id,
                index,
                start_ms,
                duration_ms,
                wav,
                policy,
                stages,
                models,
            )
            .await;
            (index, wav_len, result)
        });
        self.in_flight_bytes = self.in_flight_bytes.saturating_add(wav_len);
        self.peak_in_flight_bytes
            .fetch_max(self.in_flight_bytes, std::sync::atomic::Ordering::Relaxed);
        self.inflight.push(future);
    }

    async fn complete_next(&mut self) {
        if let Some((index, wav_len, result)) = self.inflight.next().await {
            self.in_flight_bytes = self.in_flight_bytes.saturating_sub(wav_len);
            match result {
                Ok(part) => {
                    self.parts.insert(index, part);
                }
                Err(error) => {
                    if self.first_error.is_none() {
                        self.first_error = Some(error);
                    }
                }
            }
        }
    }

    async fn finish(mut self) -> Result<Transcript, TranscribeError> {
        while !self.inflight.is_empty() {
            self.complete_next().await;
        }
        if let Some(error) = self.first_error {
            return Err(error);
        }
        let mut utterances = Vec::new();
        let mut language = None;
        let mut language_evidence = None;
        let mut provenance = Vec::new();
        let mut warnings = Vec::new();
        for (_, mut part) in self.parts {
            ensure_model_provenance(&mut part, &self.inner_models, ModelPurpose::Asr);
            merge_model_provenance(&mut provenance, part.model_provenance);
            merge_language_evidence(&mut language_evidence, part.language_evidence.take());
            if language.is_none() {
                language = part.language.take();
            }
            push_unique(&mut warnings, part.warnings);
            utterances.extend(part.utterances);
        }
        let mut transcript = Transcript {
            language_evidence,
            status: TranscriptStatus::Final,
            language,
            languages: Vec::new(),
            utterances,
            model_provenance: provenance,
            skipped_speaker_ids: Vec::new(),
            warnings,
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            invented_text_removed: Default::default(),
        };
        apply_language_review_flag(&mut transcript);
        if transcript.model_provenance.is_empty() {
            let skipped = self.inner_models.into_iter().map(|model| {
                model.provenance(
                    ModelPurpose::Asr,
                    ModelStatus::Skipped,
                    Some("no audio windows".into()),
                )
            });
            merge_model_provenance(&mut transcript.model_provenance, skipped);
        } else {
            ensure_model_provenance(&mut transcript, &self.inner_models, ModelPurpose::Asr);
        }
        Ok(transcript)
    }
}

#[allow(clippy::too_many_arguments)]
async fn submit_segment(
    coordinator: Arc<crate::batching::BatchCoordinator>,
    recording_id: u64,
    index: i64,
    start_ms: u64,
    duration_ms: u64,
    wav: Vec<u8>,
    policy: &TranscribePolicy,
    stages: Option<&dyn StageStore>,
    models: Value,
) -> Result<Transcript, TranscribeError> {
    let mut fresh = coordinator
        .submit(recording_id, duration_ms, wav, "audio/wav", policy)
        .await?;
    for utterance in &mut fresh.utterances {
        utterance.start_ms += start_ms;
        utterance.end_ms += start_ms;
        for word in &mut utterance.words {
            word.start_ms += start_ms;
            word.end_ms += start_ms;
        }
        for span in &mut utterance.contested_spans {
            span.start_ms += start_ms;
            span.end_ms += start_ms;
        }
    }
    if let Some(stages) = stages {
        let value = serde_json::to_value(&fresh).map_err(|error| {
            TranscribeError(format!("cannot encode ASR window result: {error}"))
        })?;
        stages
            .save_stage("asr_window", index, &models, &value)
            .await?;
    }
    Ok(fresh)
}

enum AudioSource<'a> {
    Bytes { bytes: &'a [u8], offset: usize },
    Reader(Box<dyn tokio::io::AsyncRead + Unpin + Send>),
    File(tokio::fs::File),
}

impl AudioSource<'_> {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, TranscribeError> {
        use tokio::io::AsyncReadExt;

        const CHUNK_BYTES: usize = 64 * 1024;
        match self {
            Self::Bytes { bytes, offset } => {
                if *offset >= bytes.len() {
                    return Ok(None);
                }
                let end = (*offset + CHUNK_BYTES).min(bytes.len());
                let chunk = bytes[*offset..end].to_vec();
                *offset = end;
                Ok(Some(chunk))
            }
            Self::Reader(reader) => {
                let mut buffer = vec![0_u8; CHUNK_BYTES];
                let read = reader.read(&mut buffer).await.map_err(|error| {
                    TranscribeError::new(format!("streaming audio read failed: {error}"))
                })?;
                if read == 0 {
                    return Ok(None);
                }
                buffer.truncate(read);
                Ok(Some(buffer))
            }
            Self::File(file) => {
                let mut buffer = vec![0_u8; CHUNK_BYTES];
                let read = file.read(&mut buffer).await.map_err(|error| {
                    TranscribeError::new(format!("streaming audio replay failed: {error}"))
                })?;
                if read == 0 {
                    return Ok(None);
                }
                buffer.truncate(read);
                Ok(Some(buffer))
            }
        }
    }
}

struct SpoolFile {
    path: std::path::PathBuf,
    file: Option<tokio::fs::File>,
}

impl SpoolFile {
    async fn new() -> Result<Self, TranscribeError> {
        let path = std::env::temp_dir().join(format!("sap-reader-{}.audio", uuid::Uuid::new_v4()));
        let file = tokio::fs::File::create(&path)
            .await
            .map_err(|error| TranscribeError::new(format!("cannot create audio spool: {error}")))?;
        Ok(Self {
            path,
            file: Some(file),
        })
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<(), TranscribeError> {
        use tokio::io::AsyncWriteExt;
        let Some(file) = &mut self.file else {
            return Ok(());
        };
        file.write_all(bytes)
            .await
            .map_err(|error| TranscribeError::new(format!("cannot spool audio: {error}")))
    }

    async fn finish(&mut self) -> Result<(), TranscribeError> {
        use tokio::io::AsyncWriteExt;
        if let Some(mut file) = self.file.take() {
            file.flush().await.map_err(|error| {
                TranscribeError::new(format!("cannot flush audio spool: {error}"))
            })?;
            file.shutdown().await.map_err(|error| {
                TranscribeError::new(format!("cannot finish audio spool: {error}"))
            })?;
        }
        Ok(())
    }
}

impl Drop for SpoolFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl ChunkedTranscriber {
    /// Wraps `inner` and enforces transcription segments of at most `window_ms` milliseconds.
    #[must_use]
    pub fn new(inner: Box<dyn Transcriber>, window_ms: u64) -> Self {
        Self::with_batching(inner, window_ms, BatchConfig::sequential())
    }

    /// Wraps `inner` with configurable parallel segment batching.
    #[must_use]
    pub fn with_batching(inner: Box<dyn Transcriber>, window_ms: u64, batch: BatchConfig) -> Self {
        Self {
            inner: Arc::from(inner),
            window_ms: window_ms.max(1000),
            second_check: LoudnessConfig::default(),
            filter_invented_text: true,
            batch: batch.normalized(),
            coordinator: OnceLock::new(),
            peak_in_flight_bytes: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Returns the peak encoded bytes held by unpolled/in-flight segment futures.
    #[must_use]
    pub fn peak_in_flight_segment_bytes(&self) -> usize {
        self.peak_in_flight_bytes
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Returns batch scheduler counters observed by this transcriber.
    #[must_use]
    pub fn batch_metrics(&self) -> BatchMetrics {
        self.coordinator
            .get()
            .map_or_else(BatchMetrics::default, |coordinator| coordinator.metrics())
    }

    fn coordinator(&self) -> &Arc<crate::batching::BatchCoordinator> {
        self.coordinator.get_or_init(|| {
            crate::batching::BatchCoordinator::new(self.inner.clone(), self.batch.clone())
        })
    }

    fn runner<'a>(
        &'a self,
        policy: &'a TranscribePolicy,
        stages: Option<&'a dyn StageStore>,
    ) -> SegmentRunner<'a> {
        let coordinator = self.coordinator().clone();
        let recording_id = coordinator.next_recording_id();
        let models = json!({"asr": self.model_identity()});
        SegmentRunner {
            inner_models: self.inner.models(),
            coordinator,
            recording_id,
            policy,
            stages,
            models,
            max_in_flight: self.batch.max_parallel_segments.max(1),
            max_in_flight_bytes: self.batch.max_queued_bytes.max(1),
            in_flight_bytes: 0,
            peak_in_flight_bytes: self.peak_in_flight_bytes.clone(),
            inflight: FuturesUnordered::new(),
            parts: BTreeMap::new(),
            first_error: None,
        }
    }

    /// Transcribes pre-segmented speech regions through the same bounded batch path.
    ///
    /// # Errors
    ///
    /// Returns the first segment error after draining in-flight segments; finished
    /// peer segments remain persisted in `stages`.
    pub async fn transcribe_segments<I>(
        &self,
        segments: I,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<Transcript, TranscribeError>
    where
        I: IntoIterator<Item = AsrSegment>,
    {
        let mut runner = self.runner(policy, stages);
        for segment in segments {
            if runner.first_error.is_some() {
                break;
            }
            runner.push(segment).await;
        }
        runner.finish().await
    }

    /// Sets thresholds for the loudness second check used when earshot finds no speech.
    #[must_use]
    pub fn with_second_check(mut self, second_check: LoudnessConfig) -> Self {
        self.second_check = second_check;
        self
    }

    /// Enables or disables invented model output filters for segments.
    #[must_use]
    pub fn with_invented_text_filter(mut self, enabled: bool) -> Self {
        self.filter_invented_text = enabled;
        self
    }

    async fn process(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
        speaker_boundaries_ms: &[u64],
    ) -> Result<Transcript, TranscribeError> {
        self.process_source(
            AudioSource::Bytes {
                bytes: audio.bytes,
                offset: 0,
            },
            policy,
            stages,
            speaker_boundaries_ms,
        )
        .await
    }

    async fn process_source(
        &self,
        mut source: AudioSource<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
        speaker_boundaries_ms: &[u64],
    ) -> Result<Transcript, TranscribeError> {
        let source_bytes = match &source {
            AudioSource::Bytes { bytes, .. } => Some(*bytes),
            _ => None,
        };
        let mut spool = match &source {
            AudioSource::Reader(_) => Some(SpoolFile::new().await?),
            _ => None,
        };
        let max_segment_ms = self.window_ms.max(1000);
        let detection_max_ms = MAX_DETECTION_CHUNK_MS.min(max_segment_ms);
        let detection_min_ms = MIN_DETECTION_CHUNK_MS.min(detection_max_ms);
        let caller_language = policy.language.as_deref().and_then(normalize_language);
        let segmentation_max_ms = if caller_language.is_some() {
            max_segment_ms
        } else {
            detection_max_ms
        };
        // #133 seam: once audio language detection labels these detection chunks,
        // join adjacent chunks with the same detected language as PCM segments up
        // to `max_segment_ms` before ASR. Until then, caller-given language skips
        // detection chunking and segments directly up to `max_segment_ms`, while
        // auto-language detection transcribes chunks and joins results below.
        let models = json!({
            "asr": self.model_identity(),
            "speaker_boundaries": boundary_identity(speaker_boundaries_ms),
            "second_check": loudness_identity(&self.second_check),
        });
        let coordinator = self.coordinator().clone();
        let recording_id = coordinator.next_recording_id();
        let mut decoder = StreamingAudioDecoder::new()?;
        let mut segmenter = SpeechSegmenter::new(segmentation_max_ms, speaker_boundaries_ms);
        let mut loudness = StreamingLoudnessDetector::new(self.second_check);
        let mut chunks = Vec::new();
        let mut provenance = Vec::new();
        let mut warnings = Vec::new();
        let mut kept_ranges = Vec::new();
        let mut index = 0_i64;
        let mut total_samples = 0_u64;
        loop {
            let Some(encoded) = source.next_chunk().await? else {
                break;
            };
            if let Some(spool) = &mut spool {
                spool.write(&encoded).await?;
            }
            decoder.push(&encoded).await?;
            let pcm = decoder.drain(std::time::Duration::from_millis(2)).await?;
            total_samples = total_samples.saturating_add(pcm.len() as u64);
            push_loudness_pcm(&mut loudness, &pcm);
            for chunk in segmenter.push(&pcm) {
                transcribe_and_collect(
                    &coordinator,
                    recording_id,
                    self.inner.as_ref(),
                    &chunk,
                    policy,
                    &mut index,
                    stages,
                    &models,
                    &mut provenance,
                    &mut warnings,
                    &mut chunks,
                    &mut kept_ranges,
                    false,
                    self.filter_invented_text,
                    &mut 0,
                )
                .await?;
            }
        }
        let tail = decoder.finish().await?;
        total_samples = total_samples.saturating_add(tail.len() as u64);
        push_loudness_pcm(&mut loudness, &tail);
        for chunk in segmenter.push(&tail) {
            transcribe_and_collect(
                &coordinator,
                recording_id,
                self.inner.as_ref(),
                &chunk,
                policy,
                &mut index,
                stages,
                &models,
                &mut provenance,
                &mut warnings,
                &mut chunks,
                &mut kept_ranges,
                false,
                self.filter_invented_text,
                &mut 0,
            )
            .await?;
        }
        for chunk in segmenter.finish() {
            transcribe_and_collect(
                &coordinator,
                recording_id,
                self.inner.as_ref(),
                &chunk,
                policy,
                &mut index,
                stages,
                &models,
                &mut provenance,
                &mut warnings,
                &mut chunks,
                &mut kept_ranges,
                false,
                self.filter_invented_text,
                &mut 0,
            )
            .await?;
        }
        let mut second_check_model_ms = None;
        let segments = loudness.finish();
        let uncovered = uncovered_second_check_segments(
            &segments,
            &kept_ranges,
            total_samples,
            ms_to_samples(self.second_check.min_run_ms),
        );
        let total_ms = samples_to_ms(total_samples);
        let (planned, disagreements) = plan_second_check_segments(
            &uncovered,
            total_samples,
            speaker_boundaries_ms,
            detection_max_ms,
        );
        if !planned.is_empty() {
            let earshot_chunks = chunks.len();
            let mut extra_model_ms = 0_u64;
            let mut extractor = SecondCheckChunkExtractor::new(planned);
            let mut decoder = StreamingAudioDecoder::new()?;
            if let Some(spool) = &mut spool {
                spool.finish().await?;
            }
            let mut replay = match source_bytes {
                Some(bytes) => AudioSource::Bytes { bytes, offset: 0 },
                None => {
                    let path = spool
                        .as_ref()
                        .ok_or_else(|| TranscribeError::new("streaming audio spool missing"))?
                        .path
                        .clone();
                    AudioSource::File(tokio::fs::File::open(&path).await.map_err(|error| {
                        TranscribeError::new(format!("cannot reopen audio spool: {error}"))
                    })?)
                }
            };
            loop {
                let Some(encoded) = replay.next_chunk().await? else {
                    break;
                };
                decoder.push(&encoded).await?;
                let pcm = decoder.drain(std::time::Duration::from_millis(2)).await?;
                let mut extracted = Vec::new();
                extractor.push(&pcm, &mut extracted);
                for chunk in extracted {
                    transcribe_and_collect(
                        &coordinator,
                        recording_id,
                        self.inner.as_ref(),
                        &chunk,
                        policy,
                        &mut index,
                        stages,
                        &models,
                        &mut provenance,
                        &mut warnings,
                        &mut chunks,
                        &mut kept_ranges,
                        true,
                        self.filter_invented_text,
                        &mut extra_model_ms,
                    )
                    .await?;
                }
            }
            let tail = decoder.finish().await?;
            let mut extracted = Vec::new();
            extractor.push(&tail, &mut extracted);
            for chunk in extracted {
                transcribe_and_collect(
                    &coordinator,
                    recording_id,
                    self.inner.as_ref(),
                    &chunk,
                    policy,
                    &mut index,
                    stages,
                    &models,
                    &mut provenance,
                    &mut warnings,
                    &mut chunks,
                    &mut kept_ranges,
                    true,
                    self.filter_invented_text,
                    &mut extra_model_ms,
                )
                .await?;
            }
            let mut extracted = Vec::new();
            extractor.finish(&mut extracted);
            for chunk in extracted {
                transcribe_and_collect(
                    &coordinator,
                    recording_id,
                    self.inner.as_ref(),
                    &chunk,
                    policy,
                    &mut index,
                    stages,
                    &models,
                    &mut provenance,
                    &mut warnings,
                    &mut chunks,
                    &mut kept_ranges,
                    true,
                    self.filter_invented_text,
                    &mut extra_model_ms,
                )
                .await?;
            }
            second_check_model_ms = Some(extra_model_ms);
            tracing::info!(
                audio_ms = total_ms,
                earshot_chunks,
                second_check_model_ms = extra_model_ms,
                disagreement_ranges = disagreements.len(),
                "loudness second check supplemented speech earshot missed"
            );
        }
        let assignments = resolve_chunk_languages(&chunks, policy, detection_min_ms);
        let max_segment_ms = self.window_ms.max(1000);
        let mut utterances = Vec::new();
        let mut segment: Vec<usize> = Vec::new();
        for chunk_index in 0..chunks.len() {
            if let Some(previous_index) = segment.last().copied() {
                let previous = &chunks[previous_index];
                let next = &chunks[chunk_index];
                let same_language = assignments[previous_index]
                    .as_ref()
                    .map(|assignment| assignment.language.as_deref())
                    .unwrap_or(None)
                    == assignments[chunk_index]
                        .as_ref()
                        .map(|assignment| assignment.language.as_deref())
                        .unwrap_or(None);
                let speaker_break = speaker_boundaries_ms
                    .iter()
                    .any(|boundary| *boundary >= previous.end_ms && *boundary <= next.start_ms);
                let gap_ok = next.start_ms <= previous.end_ms.saturating_add(MAX_SEGMENT_GAP_MS);
                let span_ok =
                    next.end_ms.saturating_sub(chunks[segment[0]].start_ms) <= max_segment_ms;
                if same_language && !speaker_break && gap_ok && span_ok {
                    segment.push(chunk_index);
                    continue;
                }
                finalize_segment(&mut chunks, &assignments, &segment, &mut utterances);
                segment.clear();
            }
            segment.push(chunk_index);
        }
        if !segment.is_empty() {
            finalize_segment(&mut chunks, &assignments, &segment, &mut utterances);
        }
        let total_ms = samples_to_ms(total_samples);
        let transcribed_ms = union_duration_ms(kept_ranges, total_ms);
        let mut invented_text_removed = sap_domain::InventedTextRemovals::default();
        for chunk in &chunks {
            invented_text_removed.add(chunk.transcript.invented_text_removed);
        }
        let mut transcript = Transcript {
            language_evidence: None,
            invented_text_removed,
            status: TranscriptStatus::Final,
            language: None,
            languages: Vec::new(),
            utterances,
            model_provenance: provenance,
            skipped_speaker_ids: Vec::new(),
            warnings,
            skipped_audio_ms: total_ms.saturating_sub(transcribed_ms),
            speech_disagreements: disagreements,
            second_check_model_ms,
        };
        transcript.update_language_summary();
        if transcript.model_provenance.is_empty() {
            let skipped = self.inner.models().into_iter().map(|model| {
                model.provenance(
                    ModelPurpose::Asr,
                    ModelStatus::Skipped,
                    Some("no speech segments".into()),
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
        self.process(audio, policy, None, &[]).await
    }

    async fn transcribe_tracked(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<Transcript, TranscribeError> {
        self.process(audio, policy, stages, &[]).await
    }

    async fn transcribe_with_boundaries(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
        speaker_boundaries_ms: &[u64],
    ) -> Result<Transcript, TranscribeError> {
        self.process(audio, policy, stages, speaker_boundaries_ms)
            .await
    }

    fn supports_reader(&self) -> bool {
        true
    }

    async fn transcribe_reader(
        &self,
        reader: Box<dyn tokio::io::AsyncRead + Unpin + Send>,
        _media_type: &str,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<Transcript, TranscribeError> {
        self.process_source(AudioSource::Reader(reader), policy, stages, &[])
            .await
    }

    fn model_identity(&self) -> Value {
        json!({
            "kind": "chunked_segments",
            "version": SEGMENTATION_VERSION,
            "inner": self.inner.model_identity(),
            "window_ms": self.window_ms,
            "second_check": loudness_identity(&self.second_check),
            "filter_invented_text": self.filter_invented_text,
            "filter_version": crate::invented::filter_identity_version(),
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
        if self.filter_invented_text {
            let keyterms = crate::modes::resolve(policy).keyterms;
            crate::invented::filter_transcript(&mut transcript, keyterms.as_deref(), false);
        }
        ensure_model_provenance(&mut transcript, &self.inner.models(), ModelPurpose::Asr);
        Ok(transcript)
    }
}

struct ChunkResult {
    start_ms: u64,
    end_ms: u64,
    transcript: Transcript,
}

#[derive(Clone)]
struct LanguageAssignment {
    language: Option<String>,
    confidence: Option<f64>,
    source: Option<LanguageSource>,
}

fn resolve_chunk_languages(
    chunks: &[ChunkResult],
    policy: &TranscribePolicy,
    detection_min_ms: u64,
) -> Vec<Option<LanguageAssignment>> {
    let caller_language = policy.language.as_deref().and_then(normalize_language);
    if let Some(language) = caller_language {
        return chunks
            .iter()
            .map(|_| {
                Some(LanguageAssignment {
                    language: Some(language.clone()),
                    confidence: Some(1.0),
                    source: Some(LanguageSource::Caller),
                })
            })
            .collect();
    }
    let mut assignments: Vec<Option<LanguageAssignment>> = vec![None; chunks.len()];
    let mut fallbacks: Vec<Option<LanguageAssignment>> = vec![None; chunks.len()];
    for (index, chunk) in chunks.iter().enumerate() {
        let raw = chunk
            .transcript
            .language
            .as_deref()
            .and_then(normalize_language)
            .or_else(|| {
                chunk.transcript.utterances.iter().find_map(|utterance| {
                    utterance.language.as_deref().and_then(normalize_language)
                })
            });
        let Some(language) = raw else {
            continue;
        };
        let confidence = chunk
            .transcript
            .utterances
            .iter()
            .find(|utterance| {
                utterance
                    .language
                    .as_deref()
                    .and_then(normalize_language)
                    .as_deref()
                    == Some(language.as_str())
            })
            .and_then(|utterance| utterance.language_confidence)
            // shortcut: ASR models report a language without a score; issue #133 adds calibrated detection.
            .or(Some(1.0));
        let assignment = LanguageAssignment {
            language: Some(language),
            confidence,
            source: Some(LanguageSource::Detected),
        };
        if chunk.end_ms.saturating_sub(chunk.start_ms) >= detection_min_ms {
            assignments[index] = Some(assignment.clone());
        }
        fallbacks[index] = Some(assignment);
    }
    for index in 0..chunks.len() {
        if assignments[index].is_some() {
            continue;
        }
        let inherited = (0..index)
            .rev()
            .find_map(|candidate| assignments[candidate].as_ref())
            .or_else(|| {
                ((index + 1)..chunks.len()).find_map(|candidate| assignments[candidate].as_ref())
            })
            .cloned();
        assignments[index] = match inherited {
            Some(mut inherited) => {
                inherited.source = Some(LanguageSource::Inherited);
                Some(inherited)
            }
            None => fallbacks[index].clone(),
        };
    }
    assignments
}

fn has_invented_text_flag(utterance: &Utterance) -> bool {
    utterance.flag_reasons.iter().any(|reason| {
        matches!(
            reason,
            sap_domain::FlagReason::PromptEcho | sap_domain::FlagReason::SubtitleCredit
        )
    })
}

fn finalize_segment(
    chunks: &mut [ChunkResult],
    assignments: &[Option<LanguageAssignment>],
    segment: &[usize],
    utterances: &mut Vec<Utterance>,
) {
    let mut parts = Vec::new();
    let mut ordered = Vec::new();
    for (position, index) in segment.iter().enumerate() {
        let assignment = assignments.get(*index).and_then(Clone::clone);
        let overlap_end = position
            .checked_sub(1)
            .map(|previous| chunks[segment[previous]].end_ms)
            .filter(|end| chunks[*index].start_ms < *end);
        for mut utterance in std::mem::take(&mut chunks[*index].transcript.utterances) {
            match &assignment {
                Some(assignment) => {
                    utterance.language = assignment.language.clone();
                    utterance.language_confidence = assignment.confidence;
                    utterance.language_source = assignment.source;
                }
                None => {
                    utterance.language = None;
                    utterance.language_confidence = None;
                    utterance.language_source = None;
                }
            }
            if let Some(overlap_end) = overlap_end {
                trim_overlapping_prefix(&mut utterance, overlap_end);
            }
            if !utterance.text.trim().is_empty() || !utterance.words.is_empty() {
                parts.push(utterance);
            } else if has_invented_text_flag(&utterance) {
                flush_merged_parts(&mut parts, &mut ordered);
                ordered.push(utterance);
            }
        }
    }
    flush_merged_parts(&mut parts, &mut ordered);
    utterances.extend(ordered);
}

fn flush_merged_parts(parts: &mut Vec<Utterance>, ordered: &mut Vec<Utterance>) {
    if let Some(merged) = merge_segment_utterances(std::mem::take(parts)) {
        ordered.push(merged);
    }
}

fn trim_overlapping_prefix(utterance: &mut Utterance, previous_end_ms: u64) {
    if utterance.words.is_empty() {
        return;
    }
    let drop_count = utterance
        .words
        .iter()
        .position(|word| word.end_ms > previous_end_ms)
        .unwrap_or(utterance.words.len());
    if drop_count == 0 {
        return;
    }
    utterance.words.drain(..drop_count);
    for span in &mut utterance.contested_spans {
        span.start_word = span.start_word.saturating_sub(drop_count);
        span.end_word = span.end_word.saturating_sub(drop_count);
    }
    utterance
        .contested_spans
        .retain(|span| span.end_word < utterance.words.len());
    if utterance.words.is_empty() {
        utterance.text.clear();
        utterance.start_ms = utterance.end_ms;
    } else {
        utterance.start_ms = utterance.words[0].start_ms;
        utterance.end_ms = utterance.end_ms.max(
            utterance
                .words
                .last()
                .map_or(utterance.end_ms, |word| word.end_ms),
        );
        utterance.text = text_from_words(&utterance.words);
    }
}

fn text_from_words(words: &[Word]) -> String {
    let mut text = String::new();
    for word in words {
        let trimmed = word.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !text.is_empty() && !rover::joins_without_space(&text, trimmed, false) {
            text.push(' ');
        }
        text.push_str(trimmed);
    }
    text
}

fn merge_segment_utterances(utterances: Vec<Utterance>) -> Option<Utterance> {
    let mut parts = utterances
        .into_iter()
        .filter(|utterance| !utterance.text.trim().is_empty() || !utterance.words.is_empty());
    let mut merged = parts.next()?;
    for next in parts {
        let base_chars = merged.text.chars().count();
        let next_chars = next.text.chars().count();
        let keyterm_start = if merged.text.is_empty() {
            merged.text = next.text;
            0
        } else if next_chars > 0 {
            let separator =
                usize::from(!rover::joins_without_space(&merged.text, &next.text, false));
            if separator > 0 {
                merged.text.push(' ');
            }
            merged.text.push_str(&next.text);
            base_chars.saturating_add(separator)
        } else {
            base_chars
        };
        let keyterm_offset = i32::try_from(keyterm_start).unwrap_or(i32::MAX);
        for mut keyterm in next.keyterms {
            keyterm.start_index = keyterm.start_index.saturating_add(keyterm_offset);
            keyterm.end_index = keyterm.end_index.saturating_add(keyterm_offset);
            merged.keyterms.push(keyterm);
        }
        let word_offset = merged.words.len();
        for mut span in next.contested_spans {
            span.start_word = span.start_word.saturating_add(word_offset);
            span.end_word = span.end_word.saturating_add(word_offset);
            merged.contested_spans.push(span);
        }
        merged.words.extend(next.words);
        merged.start_ms = merged.start_ms.min(next.start_ms);
        merged.end_ms = merged.end_ms.max(next.end_ms);
        merged.agreement_score = match (merged.agreement_score, next.agreement_score) {
            (Some(left), Some(right)) => Some(left.min(right)),
            (Some(value), None) | (None, Some(value)) => Some(value),
            (None, None) => None,
        };
        merged.confidence_score = match (merged.confidence_score, next.confidence_score) {
            (Some(left), Some(right)) => Some(left.min(right)),
            (Some(value), None) | (None, Some(value)) => Some(value),
            (None, None) => None,
        };
        for reason in next.flag_reasons {
            if !merged.flag_reasons.contains(&reason) {
                merged.flag_reasons.push(reason);
            }
        }
        merged.flagged_for_review |= next.flagged_for_review;
        if merged.speaker.is_none() {
            merged.speaker = next.speaker;
        } else if next.speaker.is_some() && merged.speaker != next.speaker {
            merged.speaker = None;
        }
    }
    Some(merged)
}

fn loudness_identity(config: &LoudnessConfig) -> Value {
    json!({
        "raised_floor_db": config.raised_floor_db,
        "margin_db": config.margin_db,
        "min_run_ms": config.min_run_ms,
        "loud_frame_share": config.loud_frame_share,
    })
}

fn push_loudness_pcm(detector: &mut StreamingLoudnessDetector, pcm: &[i16]) {
    let floats: Vec<f32> = pcm
        .iter()
        .map(|sample| f32::from(*sample) / 32_768.0)
        .collect();
    detector.push(&floats);
}

fn union_duration_ms(mut ranges: Vec<(u64, u64)>, total_ms: u64) -> u64 {
    ranges.retain(|(start, end)| end > start);
    ranges.sort_unstable();
    let mut covered = 0_u64;
    let mut current: Option<(u64, u64)> = None;
    for (start, end) in ranges {
        let start = start.min(total_ms);
        let end = end.min(total_ms);
        if end <= start {
            continue;
        }
        match current {
            Some((current_start, current_end)) if start <= current_end => {
                current = Some((current_start, current_end.max(end)));
            }
            Some((current_start, current_end)) => {
                covered = covered.saturating_add(current_end.saturating_sub(current_start));
                current = Some((start, end));
            }
            None => current = Some((start, end)),
        }
    }
    if let Some((start, end)) = current {
        covered = covered.saturating_add(end.saturating_sub(start));
    }
    covered
}

struct PlannedSecondCheckChunk {
    start_ms: u64,
    end_ms: u64,
    start_sample: u64,
    end_sample: u64,
}

fn uncovered_second_check_segments(
    segments: &[sap_audio::vad::SpeechSegment],
    covered_ms: &[(u64, u64)],
    total_samples: u64,
    min_samples: u64,
) -> Vec<sap_audio::vad::SpeechSegment> {
    if segments.is_empty() {
        return Vec::new();
    }
    let mut covered: Vec<(u64, u64)> = covered_ms
        .iter()
        .filter_map(|(start, end)| {
            let start = ms_to_samples(*start).min(total_samples);
            let end = ms_to_samples(*end).min(total_samples);
            (end > start).then_some((start, end))
        })
        .collect();
    covered.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for (start, end) in covered {
        if let Some(previous) = merged.last_mut()
            && start <= previous.1
        {
            previous.1 = previous.1.max(end);
            continue;
        }
        merged.push((start, end));
    }
    let mut out = Vec::new();
    for segment in segments {
        let mut start = seconds_to_sample(segment.start).min(total_samples);
        let end = seconds_to_sample(segment.end).min(total_samples);
        if end <= start {
            continue;
        }
        for (covered_start, covered_end) in &merged {
            if *covered_end <= start {
                continue;
            }
            if *covered_start >= end {
                break;
            }
            if *covered_start > start {
                let piece_end = (*covered_start).min(end);
                if piece_end.saturating_sub(start) >= min_samples {
                    out.push(sap_audio::vad::SpeechSegment {
                        start: start as f64 / 16_000.0,
                        end: piece_end as f64 / 16_000.0,
                    });
                }
            }
            start = start.max(*covered_end);
            if start >= end {
                break;
            }
        }
        if end.saturating_sub(start) >= min_samples {
            out.push(sap_audio::vad::SpeechSegment {
                start: start as f64 / 16_000.0,
                end: end as f64 / 16_000.0,
            });
        }
    }
    out
}

fn plan_second_check_segments(
    segments: &[sap_audio::vad::SpeechSegment],
    total_samples: u64,
    speaker_boundaries_ms: &[u64],
    max_chunk_ms: u64,
) -> (Vec<PlannedSecondCheckChunk>, Vec<SpeechDisagreementRange>) {
    let max_samples = ms_to_samples(max_chunk_ms.max(1));
    let mut boundaries: Vec<u64> = speaker_boundaries_ms
        .iter()
        .map(|boundary| ms_to_samples(*boundary))
        .filter(|boundary| *boundary > 0)
        .collect();
    boundaries.sort_unstable();
    boundaries.dedup();
    let mut planned = Vec::new();
    let mut disagreements = Vec::new();
    for segment in segments {
        let start = seconds_to_sample(segment.start).min(total_samples);
        let end = seconds_to_sample(segment.end).min(total_samples);
        if end <= start {
            continue;
        }
        disagreements.push(SpeechDisagreementRange {
            start_ms: samples_to_ms(start),
            end_ms: samples_to_ms(end),
        });
        let mut cuts = vec![start];
        let first = boundaries.partition_point(|boundary| *boundary <= start);
        for boundary in &boundaries[first..] {
            if *boundary >= end {
                break;
            }
            cuts.push(*boundary);
        }
        cuts.push(end);
        for pair in cuts.windows(2) {
            let mut cursor = pair[0];
            while cursor < pair[1] {
                let piece_end = cursor.saturating_add(max_samples).min(pair[1]);
                if piece_end > cursor {
                    planned.push(PlannedSecondCheckChunk {
                        start_ms: samples_to_ms(cursor),
                        end_ms: samples_to_ms(piece_end),
                        start_sample: cursor,
                        end_sample: piece_end,
                    });
                }
                cursor = piece_end;
            }
        }
    }
    (planned, merge_disagreement_ranges(disagreements))
}

fn merge_disagreement_ranges(
    mut ranges: Vec<SpeechDisagreementRange>,
) -> Vec<SpeechDisagreementRange> {
    ranges.retain(|range| range.end_ms > range.start_ms);
    ranges.sort_unstable_by_key(|range| (range.start_ms, range.end_ms));
    let mut merged: Vec<SpeechDisagreementRange> = Vec::new();
    for range in ranges {
        if let Some(previous) = merged.last_mut()
            && range.start_ms <= previous.end_ms
        {
            previous.end_ms = previous.end_ms.max(range.end_ms);
            continue;
        }
        merged.push(range);
    }
    merged
}

struct SecondCheckChunkExtractor {
    chunks: std::collections::VecDeque<PlannedSecondCheckChunk>,
    buffer: Vec<i16>,
    buffer_start_sample: u64,
    stream_samples: u64,
}

impl SecondCheckChunkExtractor {
    fn new(chunks: Vec<PlannedSecondCheckChunk>) -> Self {
        Self {
            chunks: chunks.into(),
            buffer: Vec::new(),
            buffer_start_sample: 0,
            stream_samples: 0,
        }
    }

    fn push(&mut self, pcm: &[i16], out: &mut Vec<DetectionChunk>) {
        self.buffer.extend_from_slice(pcm);
        self.stream_samples = self.stream_samples.saturating_add(pcm.len() as u64);
        self.emit(out);
    }

    fn finish(mut self, out: &mut Vec<DetectionChunk>) {
        self.emit(out);
    }

    fn emit(&mut self, out: &mut Vec<DetectionChunk>) {
        while self
            .chunks
            .front()
            .is_some_and(|chunk| chunk.end_sample <= self.stream_samples)
        {
            let Some(chunk) = self.chunks.pop_front() else {
                break;
            };
            let start = chunk.start_sample.saturating_sub(self.buffer_start_sample);
            let end = chunk.end_sample.saturating_sub(self.buffer_start_sample);
            let start = usize::try_from(start)
                .unwrap_or(usize::MAX)
                .min(self.buffer.len());
            let end = usize::try_from(end)
                .unwrap_or(usize::MAX)
                .min(self.buffer.len());
            if end > start {
                out.push(DetectionChunk {
                    start_ms: chunk.start_ms,
                    end_ms: chunk.end_ms,
                    pcm: self.buffer[start..end].to_vec(),
                });
            }
        }
        let keep = self.chunks.front().map_or(self.stream_samples, |chunk| {
            chunk.start_sample.max(self.buffer_start_sample)
        });
        let keep = keep.min(self.stream_samples);
        let drop = keep.saturating_sub(self.buffer_start_sample);
        if drop > 0 {
            let drop = usize::try_from(drop)
                .unwrap_or(usize::MAX)
                .min(self.buffer.len());
            self.buffer.drain(..drop);
            self.buffer_start_sample = self.buffer_start_sample.saturating_add(drop as u64);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn transcribe_and_collect(
    coordinator: &Arc<crate::batching::BatchCoordinator>,
    recording_id: u64,
    inner: &dyn Transcriber,
    chunk: &DetectionChunk,
    policy: &TranscribePolicy,
    index: &mut i64,
    stages: Option<&dyn StageStore>,
    models: &Value,
    provenance: &mut Vec<ModelProvenance>,
    warnings: &mut Vec<String>,
    chunks: &mut Vec<ChunkResult>,
    kept_ranges: &mut Vec<(u64, u64)>,
    second_check: bool,
    filter_invented_text: bool,
    extra_model_ms: &mut u64,
) -> Result<(), TranscribeError> {
    let chunk_index = *index;
    *index += 1;
    let started = second_check.then(std::time::Instant::now);
    let mut transcript = transcribe_detection_chunk(
        coordinator,
        recording_id,
        inner,
        chunk,
        policy,
        chunk_index,
        stages,
        models,
        provenance,
        warnings,
        second_check,
        filter_invented_text,
    )
    .await?;
    if let Some(started) = started {
        *extra_model_ms = extra_model_ms
            .saturating_add(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    }
    if second_check {
        let whole = transcript
            .utterances
            .iter()
            .map(|utterance| utterance.text.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if is_stock_phrase(&whole) {
            return Ok(());
        }
        mark_uncertain(&mut transcript);
    }
    chunks.push(ChunkResult {
        start_ms: chunk.start_ms,
        end_ms: chunk.end_ms,
        transcript,
    });
    kept_ranges.push((chunk.start_ms, chunk.end_ms));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn transcribe_detection_chunk(
    coordinator: &Arc<crate::batching::BatchCoordinator>,
    recording_id: u64,
    inner: &dyn Transcriber,
    chunk: &DetectionChunk,
    policy: &TranscribePolicy,
    chunk_index: i64,
    stages: Option<&dyn StageStore>,
    models: &Value,
    provenance: &mut Vec<sap_domain::ModelProvenance>,
    warnings: &mut Vec<String>,
    second_check: bool,
    filter_invented_text: bool,
) -> Result<Transcript, TranscribeError> {
    let mut part =
        if let Some(stages) = stages {
            match stages
                .load_stage(ASR_SEGMENT_STAGE, chunk_index, models)
                .await?
            {
                Some(value) => Some(serde_json::from_value::<Transcript>(value).map_err(
                    |error| TranscribeError(format!("invalid saved ASR segment result: {error}")),
                )?),
                None => None,
            }
        } else {
            None
        };
    if part.is_none() {
        let wav = pcm16k_to_wav(&chunk.pcm)?;
        let mut fresh = coordinator
            .submit(
                recording_id,
                chunk.end_ms.saturating_sub(chunk.start_ms),
                wav,
                "audio/wav",
                policy,
            )
            .await?;
        offset_transcript(&mut fresh, chunk.start_ms);
        if filter_invented_text {
            let keyterms = crate::modes::resolve(policy).keyterms;
            crate::invented::filter_transcript(&mut fresh, keyterms.as_deref(), second_check);
        }
        if let Some(stages) = stages {
            let value = serde_json::to_value(&fresh).map_err(|error| {
                TranscribeError(format!("cannot encode ASR segment result: {error}"))
            })?;
            stages
                .save_stage(ASR_SEGMENT_STAGE, chunk_index, models, &value)
                .await?;
        }
        part = Some(fresh);
    }
    let Some(mut part) = part else {
        return Err(TranscribeError::new("missing ASR segment result"));
    };
    if filter_invented_text && second_check {
        let keyterms = crate::modes::resolve(policy).keyterms;
        crate::invented::filter_transcript(&mut part, keyterms.as_deref(), true);
    }
    ensure_model_provenance(&mut part, &inner.models(), ModelPurpose::Asr);
    merge_model_provenance(provenance, std::mem::take(&mut part.model_provenance));
    push_unique(warnings, std::mem::take(&mut part.warnings));
    Ok(part)
}

fn offset_transcript(transcript: &mut Transcript, offset_ms: u64) {
    for utterance in &mut transcript.utterances {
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
}

/// Runs several transcribers concurrently and merges successes with ROVER voting.
pub struct MultiModelTranscriber {
    models: Vec<(Box<dyn Transcriber>, f32)>,
    confidence_config: ConfidenceConfig,
}

impl MultiModelTranscriber {
    /// Creates a multi-model transcriber with model voting weights.
    #[must_use]
    pub fn new(models: Vec<(Box<dyn Transcriber>, f32)>) -> Self {
        Self {
            models,
            confidence_config: ConfidenceConfig::default(),
        }
    }

    /// Sets the default review threshold used when a request does not override it.
    #[must_use]
    pub fn with_qa_flag_threshold(mut self, threshold: f64) -> Self {
        self.confidence_config.default.threshold = threshold;
        self
    }

    /// Sets the per-model confidence calibration and default review threshold.
    #[must_use]
    pub fn with_confidence_config(mut self, config: ConfidenceConfig) -> Self {
        self.confidence_config = config;
        self
    }

    fn review_threshold_override(
        &self,
        policy: &TranscribePolicy,
    ) -> Result<Option<f64>, TranscribeError> {
        if let Some(threshold) = policy.qa_flag_threshold
            && (!threshold.is_finite() || !(0.0..=1.0).contains(&threshold))
        {
            return Err(TranscribeError::new(
                "qa_flag_threshold must be between 0 and 1",
            ));
        }
        Ok(policy.qa_flag_threshold)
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
                    let model_infos = model.models();
                    ensure_model_provenance(&mut transcript, &model_infos, ModelPurpose::Asr);
                    hypotheses.push(WeightedHypothesis {
                        transcript,
                        weight: *weight,
                        supported_languages: model.supported_languages(),
                        word_confidence_available: model_infos
                            .iter()
                            .any(|info| info.word_confidence),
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
        let qa_flag_threshold = self.review_threshold_override(policy)?;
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
        let mut transcript = rover_vote_hypotheses_with_review(
            hypotheses,
            &self.confidence_config,
            qa_flag_threshold,
        )?;
        push_unique(&mut transcript.warnings, warnings);
        merge_model_provenance(&mut transcript.model_provenance, failures);
        Ok(transcript)
    }

    async fn transcribe_batch(
        &self,
        clips: &[AudioInput<'_>],
        policy: &TranscribePolicy,
    ) -> Vec<Result<Transcript, TranscribeError>> {
        if clips.is_empty() {
            return Vec::new();
        }
        if self.models.is_empty() {
            let message = "no ASR models are configured";
            return clips
                .iter()
                .map(|_| Err(TranscribeError::new(message)))
                .collect();
        }
        let qa_flag_threshold = match self.review_threshold_override(policy) {
            Ok(threshold) => threshold,
            Err(error) => {
                let message = error.to_string();
                return clips
                    .iter()
                    .map(|_| Err(TranscribeError::new(message.clone())))
                    .collect();
            }
        };
        let mut errors = Vec::new();
        let mut failures = Vec::new();
        let active = self.eligible_models(policy, &mut errors, &mut failures);
        if active.is_empty() {
            let message = format!(
                "no ASR model supports the requested language: {}",
                errors.join("; ")
            );
            return clips
                .iter()
                .map(|_| Err(TranscribeError::new(message.clone())))
                .collect();
        }
        let skipped_failures = failures.clone();
        let skipped_errors = errors.clone();
        let futures = active
            .iter()
            .map(|(model, _)| model.transcribe_batch(clips, policy));
        let model_results = futures_util::future::join_all(futures).await;
        let mut per_clip: Vec<Vec<Option<Result<Transcript, TranscribeError>>>> = (0..clips.len())
            .map(|_| (0..active.len()).map(|_| None).collect())
            .collect();
        for (model_index, model_batch) in model_results.into_iter().enumerate() {
            for (clip_index, result) in model_batch.into_iter().take(clips.len()).enumerate() {
                if let Some(row) = per_clip.get_mut(clip_index)
                    && let Some(slot) = row.get_mut(model_index)
                {
                    *slot = Some(result);
                }
            }
        }
        per_clip
            .into_iter()
            .map(|row| {
                let results: Vec<Result<Transcript, TranscribeError>> = row
                    .into_iter()
                    .map(|slot| {
                        slot.unwrap_or_else(|| {
                            Err(TranscribeError::new(
                                "model returned fewer batch results than clips",
                            ))
                        })
                    })
                    .collect();
                let mut errors = skipped_errors.clone();
                let mut failures = Vec::new();
                let hypotheses =
                    Self::collect_hypotheses(results, &active, &mut errors, &mut failures);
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
                let mut transcript = rover_vote_hypotheses_with_review(
                    hypotheses,
                    &self.confidence_config,
                    qa_flag_threshold,
                )?;
                push_unique(&mut transcript.warnings, warnings);
                merge_model_provenance(
                    &mut transcript.model_provenance,
                    skipped_failures.iter().cloned().chain(failures),
                );
                Ok(transcript)
            })
            .collect()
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
        let qa_flag_threshold = self.review_threshold_override(policy)?;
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
        let mut transcript = rover_vote_hypotheses_with_review(
            hypotheses,
            &self.confidence_config,
            qa_flag_threshold,
        )?;
        push_unique(&mut transcript.warnings, warnings);
        merge_model_provenance(&mut transcript.model_provenance, failures);
        Ok(transcript)
    }
}

/// Applies single-model review scoring to transcripts that were not scored by ROVER.
pub struct ReviewFlagTranscriber {
    inner: Box<dyn Transcriber>,
    confidence_config: ConfidenceConfig,
}

impl ReviewFlagTranscriber {
    /// Wraps a transcriber with per-model confidence review scoring.
    #[must_use]
    pub fn new(inner: Box<dyn Transcriber>, confidence_config: ConfidenceConfig) -> Self {
        Self {
            inner,
            confidence_config,
        }
    }

    fn apply(
        &self,
        mut transcript: Transcript,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        if let Some(threshold) = policy.qa_flag_threshold
            && (!threshold.is_finite() || !(0.0..=1.0).contains(&threshold))
        {
            return Err(TranscribeError::new(
                "qa_flag_threshold must be between 0 and 1",
            ));
        }
        let models = self.inner.models();
        let model = transcript_model_name(&transcript, &models);
        let model_word_confidence = models
            .iter()
            .find(|info| info.model == model)
            .or_else(|| models.first())
            .is_some_and(|info| info.word_confidence);
        let warnings = transcript.warnings.clone();
        for utterance in &mut transcript.utterances {
            if utterance.agreement_score.is_some() || utterance.confidence_score.is_some() {
                continue;
            }
            if !model_word_confidence {
                for word in &mut utterance.words {
                    word.confidence = None;
                }
            }
            let preserved: Vec<sap_domain::FlagReason> = utterance
                .flag_reasons
                .iter()
                .copied()
                .filter(|reason| {
                    matches!(
                        reason,
                        sap_domain::FlagReason::UncertainSpeechDetection
                            | sap_domain::FlagReason::PromptEcho
                            | sap_domain::FlagReason::SubtitleCredit
                    )
                })
                .collect();
            let forced_flag = preserved.iter().any(|reason| {
                matches!(
                    reason,
                    sap_domain::FlagReason::UncertainSpeechDetection
                        | sap_domain::FlagReason::PromptEcho
                        | sap_domain::FlagReason::SubtitleCredit
                )
            });
            let review = score_single_model_utterance(
                utterance,
                &model,
                model_word_confidence,
                &warnings,
                &self.confidence_config,
                policy.qa_flag_threshold,
            );
            utterance.confidence_score = review.confidence_score;
            utterance.flagged_for_review = review.flagged || forced_flag;
            let mut reasons = review.reasons;
            for reason in preserved {
                if !reasons.contains(&reason) {
                    reasons.push(reason);
                }
            }
            utterance.flag_reasons = reasons;
            utterance.contested_spans = review
                .spans
                .iter()
                .filter_map(|span| rover::contested_span(span, &utterance.words))
                .collect();
        }
        Ok(transcript)
    }
}

fn transcript_model_name(transcript: &Transcript, models: &[ModelInfo]) -> String {
    transcript
        .model_provenance
        .iter()
        .find(|entry| entry.purpose == ModelPurpose::Asr && entry.status == ModelStatus::Succeeded)
        .or_else(|| {
            transcript
                .model_provenance
                .iter()
                .find(|entry| entry.purpose == ModelPurpose::Asr)
        })
        .map(|entry| entry.model.clone())
        .or_else(|| models.first().map(|info| info.model.clone()))
        .unwrap_or_else(|| "unknown".to_owned())
}

#[async_trait]
impl Transcriber for ReviewFlagTranscriber {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        let transcript = self.inner.transcribe(audio, policy).await?;
        self.apply(transcript, policy)
    }

    async fn transcribe_tracked(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<Transcript, TranscribeError> {
        let transcript = self.inner.transcribe_tracked(audio, policy, stages).await?;
        self.apply(transcript, policy)
    }

    async fn transcribe_with_boundaries(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
        speaker_boundaries_ms: &[u64],
    ) -> Result<Transcript, TranscribeError> {
        let transcript = self
            .inner
            .transcribe_with_boundaries(audio, policy, stages, speaker_boundaries_ms)
            .await?;
        self.apply(transcript, policy)
    }

    async fn transcribe_output(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<TranscriptionOutput, TranscribeError> {
        let mut output = self.inner.transcribe_output(audio, policy, stages).await?;
        output.transcript = self.apply(output.transcript, policy)?;
        Ok(output)
    }

    fn supports_reader(&self) -> bool {
        self.inner.supports_reader()
    }

    async fn transcribe_reader(
        &self,
        reader: Box<dyn tokio::io::AsyncRead + Unpin + Send>,
        media_type: &str,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<Transcript, TranscribeError> {
        let transcript = self
            .inner
            .transcribe_reader(reader, media_type, policy, stages)
            .await?;
        self.apply(transcript, policy)
    }

    fn model_identity(&self) -> Value {
        self.inner.model_identity()
    }

    fn supports_source(&self) -> bool {
        self.inner.supports_source()
    }

    fn models(&self) -> Vec<ModelInfo> {
        self.inner.models()
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.inner.supported_languages()
    }

    async fn transcribe_source(
        &self,
        url: &str,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        let transcript = self.inner.transcribe_source(url, policy).await?;
        self.apply(transcript, policy)
    }

    fn supports_streaming(&self) -> bool {
        self.inner.supports_streaming()
    }

    async fn open_stream(
        &self,
        language: Option<&str>,
    ) -> Result<Box<dyn streaming::StreamingSession>, TranscribeError> {
        self.inner.open_stream(language).await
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
    #[serde(default)]
    usage: Option<sap_telemetry::ModelUsageReport>,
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
        let call =
            crate::telemetry::ModelCall::start("diarize", self.model.model.clone(), &self.base_url);
        let wav = decode_to_wav(audio.bytes, audio.media_type).await?;
        let audio_seconds = wav_duration_ms(&wav).and_then(crate::telemetry::audio_seconds);
        let mut request = apply_bearer(
            call.attach(
                self.client
                    .post(format!("{}/diarize", self.base_url))
                    .body(wav.into_owned()),
            ),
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
            let status = response.status();
            let usage = crate::telemetry::error_usage(response).await;
            call.fail_with_usage("http_status", usage);
            return Err(TranscribeError::new(format!(
                "diarization service returned {status}"
            )));
        }
        let parsed: DiarizeResponse = response.json().await.map_err(|error| {
            TranscribeError::new(format!("invalid diarization response: {error}"))
        })?;
        let turns = parsed
            .turns
            .into_iter()
            .map(|turn| DiarizationTurn {
                start_ms: seconds_to_ms(turn.start),
                end_ms: seconds_to_ms(turn.end),
                speaker: turn.speaker,
            })
            .collect();
        call.success_with_usage(
            audio_seconds.or(parsed.usage.as_ref().and_then(|usage| usage.audio_seconds)),
            parsed.usage,
        );
        Ok(turns)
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
        let mut diarization = None;
        let mut speaker_boundaries = Vec::new();
        if let Some(diarizer) = &self.diarizer {
            let model = diarizer.model();
            let embedding_model_id = diarizer.embedding_model_id().map(str::to_owned);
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
            speaker_boundaries = speaker_split_boundaries(&output.turns);
            diarization = Some((model, embedding_model_id, output));
        }
        let mut transcript = self
            .transcriber
            .transcribe_with_boundaries(decoded, policy, stages, &speaker_boundaries)
            .await?;
        ensure_model_provenance(
            &mut transcript,
            &self.transcriber.models(),
            ModelPurpose::Asr,
        );
        let mut speaker_embeddings = Vec::new();
        let mut embedding_model_id = None;
        if let Some((model, embedding_model, output)) = diarization {
            merge_model_provenance(
                &mut transcript.model_provenance,
                [model.provenance(ModelPurpose::Diarization, ModelStatus::Succeeded, None)],
            );
            assign_speakers(&mut transcript.utterances, &output.turns);
            speaker_embeddings = output.speaker_embeddings;
            embedding_model_id = embedding_model;
        }
        Ok(TranscriptionOutput {
            transcript,
            speaker_embeddings,
            embedding_model_id,
        })
    }
}

fn speaker_split_boundaries(turns: &[DiarizationTurn]) -> Vec<u64> {
    let mut sorted: Vec<&DiarizationTurn> = turns.iter().collect();
    sorted.sort_by_key(|turn| (turn.start_ms, turn.end_ms));
    let mut boundaries = Vec::new();
    let mut previous_speaker: Option<&str> = None;
    for turn in sorted {
        if turn.start_ms > 0
            && previous_speaker.is_some_and(|previous| previous != turn.speaker.as_str())
        {
            boundaries.push(turn.start_ms);
        }
        previous_speaker = Some(turn.speaker.as_str());
    }
    boundaries.sort_unstable();
    boundaries.dedup();
    boundaries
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

    fn supports_reader(&self) -> bool {
        self.diarizer.is_none() && self.transcriber.supports_reader()
    }

    async fn transcribe_reader(
        &self,
        reader: Box<dyn tokio::io::AsyncRead + Unpin + Send>,
        media_type: &str,
        policy: &TranscribePolicy,
        stages: Option<&dyn StageStore>,
    ) -> Result<Transcript, TranscribeError> {
        if self.diarizer.is_some() {
            return Err(TranscribeError::new(
                "transcriber does not support streaming input with diarization",
            ));
        }
        let mut transcript = self
            .transcriber
            .transcribe_reader(reader, media_type, policy, stages)
            .await?;
        ensure_model_provenance(
            &mut transcript,
            &self.transcriber.models(),
            ModelPurpose::Asr,
        );
        Ok(transcript)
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
        let language = utterance.language.clone();
        let language_confidence = utterance.language_confidence;
        let language_source = utterance.language_source;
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
                confidence_score: utterance.confidence_score,
                flagged_for_review,
                flag_reasons: utterance.flag_reasons.clone(),
                contested_spans: split_spans,
                keyterms: Vec::new(),
                echo: None,
                language: language.clone(),
                language_confidence,
                language_source,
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
    #[serde(default)]
    usage: Option<sap_telemetry::ModelUsageReport>,
}

#[async_trait]
impl Embedder for HttpEmbedder {
    #[tracing::instrument(skip_all, level = "debug", fields(bytes = audio.bytes.len(), media_type = audio.media_type))]
    async fn embed(&self, audio: AudioInput<'_>) -> Result<Vec<f32>, TranscribeError> {
        let call =
            crate::telemetry::ModelCall::start("embed", self.model.model.clone(), &self.base_url);
        let audio_seconds = wav_duration_ms(audio.bytes).and_then(crate::telemetry::audio_seconds);
        let request = call.attach(
            self.client
                .post(format!("{}/embed", self.base_url))
                .header("Content-Type", audio.media_type)
                .body(audio.bytes.to_vec()),
        );
        let response = apply_bearer(request, self.token.as_deref())
            .send()
            .await
            .map_err(|error| TranscribeError::new(format!("embedding request failed: {error}")))?;
        if !response.status().is_success() {
            let status = response.status();
            let usage = crate::telemetry::error_usage(response).await;
            call.fail_with_usage("http_status", usage);
            return Err(TranscribeError::new(format!(
                "embedding service returned {status}"
            )));
        }
        let parsed: EmbedResponse = response.json().await.map_err(|error| {
            TranscribeError::new(format!("invalid embedding response: {error}"))
        })?;
        call.success_with_usage(
            audio_seconds.or(parsed.usage.as_ref().and_then(|usage| usage.audio_seconds)),
            parsed.usage,
        );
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

/// Maximum PCM samples buffered inside the streaming decoder while applying backpressure.
pub const MAX_STREAMING_DECODER_BUFFERED_SAMPLES: usize = 16_000 * 30;
const DECODER_CHANNEL_CAPACITY: usize = 2;

/// Incremental audio decoder: Symphonia/Rubato first, ffmpeg process fallback.
///
/// Decoder input and output channels are bounded; callers that push without draining
/// receive a backpressure error once the bounded PCM buffer is full instead of
/// growing memory without limit.
pub struct StreamingAudioDecoder {
    backend: StreamingBackend,
    buffered: VecDeque<Result<Vec<i16>, String>>,
    buffered_samples: usize,
    peak_buffered_samples: usize,
    ended: bool,
}

enum StreamingBackend {
    Symphonia {
        sender: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
        receiver: tokio::sync::mpsc::Receiver<Result<Vec<i16>, String>>,
    },
    Ffmpeg {
        sender: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
        receiver: tokio::sync::mpsc::Receiver<Result<Vec<i16>, String>>,
        child: Box<tokio::process::Child>,
        writer: tokio::task::JoinHandle<()>,
        reader: tokio::task::JoinHandle<()>,
    },
}

const STREAMING_DECODER_BUFFER_FULL: &str =
    "streaming decoder output buffer is full; drain before pushing more audio";

fn buffer_pcm_result(
    buffered: &mut VecDeque<Result<Vec<i16>, String>>,
    buffered_samples: &mut usize,
    peak_buffered_samples: &mut usize,
    result: Result<Vec<i16>, String>,
) -> Result<(), TranscribeError> {
    match result {
        Ok(samples) => {
            if samples.is_empty() {
                return Ok(());
            }
            let next = buffered_samples.saturating_add(samples.len());
            *buffered_samples = next;
            *peak_buffered_samples = (*peak_buffered_samples).max(next);
            buffered.push_back(Ok(samples));
            Ok(())
        }
        Err(error) => Err(TranscribeError::new(error)),
    }
}

impl StreamingAudioDecoder {
    fn from_parts(backend: StreamingBackend) -> Self {
        Self {
            backend,
            buffered: VecDeque::new(),
            buffered_samples: 0,
            peak_buffered_samples: 0,
            ended: false,
        }
    }

    /// Starts the preferred streaming decoder (Symphonia/Opus + Rubato).
    #[tracing::instrument(level = "debug")]
    pub fn new() -> Result<Self, TranscribeError> {
        let (sender, receiver) = start_symphonia_stream().map_err(TranscribeError::new)?;
        Ok(Self::from_parts(StreamingBackend::Symphonia {
            sender: Some(sender),
            receiver,
        }))
    }

    /// Starts the ffmpeg streaming fallback explicitly.
    #[tracing::instrument(level = "debug")]
    pub fn new_ffmpeg() -> Result<Self, TranscribeError> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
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
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|error| {
                TranscribeError::new(format!("cannot start streaming decoder: {error}"))
            })?;
        let stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");
        let (bytes_tx, mut bytes_rx) =
            tokio::sync::mpsc::channel::<Vec<u8>>(DECODER_CHANNEL_CAPACITY);
        let (pcm_tx, pcm_rx) =
            tokio::sync::mpsc::channel::<Result<Vec<i16>, String>>(DECODER_CHANNEL_CAPACITY);
        let writer_pcm = pcm_tx.clone();
        let writer = tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(chunk) = bytes_rx.recv().await {
                if let Err(error) = stdin.write_all(&chunk).await {
                    let _ = writer_pcm
                        .send(Err(format!("streaming decoder write failed: {error}")))
                        .await;
                    break;
                }
            }
            let _ = stdin.shutdown().await;
        });
        let reader = tokio::spawn(async move {
            let mut leftover: Option<u8> = None;
            let mut buffer = vec![0_u8; 16 * 1024];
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
                if !samples.is_empty() && pcm_tx.send(Ok(samples)).await.is_err() {
                    break;
                }
            }
        });
        Ok(Self::from_parts(StreamingBackend::Ffmpeg {
            sender: Some(bytes_tx),
            receiver: pcm_rx,
            child: Box::new(child),
            writer,
            reader,
        }))
    }

    /// Pushes encoded audio bytes into the decoder.
    #[tracing::instrument(skip_all, level = "trace", fields(bytes = bytes.len()))]
    pub async fn push(&mut self, bytes: &[u8]) -> Result<(), TranscribeError> {
        let Self {
            backend,
            buffered,
            buffered_samples,
            peak_buffered_samples,
            ended,
        } = self;
        if *ended {
            return Err(TranscribeError::new("symphonia decoder is finished"));
        }
        let (sender, receiver) = match backend {
            StreamingBackend::Symphonia { sender, receiver }
            | StreamingBackend::Ffmpeg {
                sender, receiver, ..
            } => (sender, receiver),
        };
        let sender = sender
            .as_ref()
            .ok_or_else(|| TranscribeError::new("symphonia decoder is finished"))?;
        let mut payload = Some(bytes.to_vec());
        loop {
            if *buffered_samples >= MAX_STREAMING_DECODER_BUFFERED_SAMPLES {
                return Err(TranscribeError::new(STREAMING_DECODER_BUFFER_FULL));
            }
            if let Some(chunk) = payload.take() {
                match sender.try_send(chunk) {
                    Ok(()) => return Ok(()),
                    Err(tokio::sync::mpsc::error::TrySendError::Full(chunk)) => {
                        payload = Some(chunk);
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                        return Err(TranscribeError::new("symphonia decoder stopped"));
                    }
                }
            }
            loop {
                match receiver.try_recv() {
                    Ok(result) => {
                        buffer_pcm_result(
                            buffered,
                            buffered_samples,
                            peak_buffered_samples,
                            result,
                        )?;
                    }
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                        return Err(TranscribeError::new("symphonia decoder stopped"));
                    }
                }
            }
            if *buffered_samples >= MAX_STREAMING_DECODER_BUFFERED_SAMPLES {
                return Err(TranscribeError::new(STREAMING_DECODER_BUFFER_FULL));
            }
            tokio::select! {
                permit = sender.reserve() => {
                    let permit = permit.map_err(|_| TranscribeError::new("symphonia decoder stopped"))?;
                    if let Some(chunk) = payload.take() {
                        permit.send(chunk);
                    }
                    return Ok(());
                }
                result = receiver.recv() => {
                    let Some(result) = result else {
                        return Err(TranscribeError::new("symphonia decoder stopped"));
                    };
                    buffer_pcm_result(
                        buffered,
                        buffered_samples,
                        peak_buffered_samples,
                        result,
                    )?;
                }
            }
        }
    }

    /// Returns whether `error` is decoder backpressure (drain and retry the same bytes).
    #[must_use]
    pub fn is_buffer_full_error(error: &TranscribeError) -> bool {
        error
            .0
            .starts_with("streaming decoder output buffer is full")
    }

    /// Pushes encoded bytes while draining decoded PCM callbacks and retrying backpressure.
    ///
    /// Backpressure never drops decoded samples: the overflowing chunk stays buffered
    /// and is delivered to `on_pcm` before the push retries.
    ///
    /// # Errors
    ///
    /// Returns a fatal decoder error.
    pub async fn push_with<F>(&mut self, bytes: &[u8], mut on_pcm: F) -> Result<(), TranscribeError>
    where
        F: FnMut(Vec<i16>),
    {
        loop {
            match self.push(bytes).await {
                Ok(()) => {
                    while let Some(samples) = self.try_next_pcm()? {
                        on_pcm(samples);
                    }
                    return Ok(());
                }
                Err(error) if Self::is_buffer_full_error(&error) => {
                    while let Some(samples) = self.try_next_pcm()? {
                        on_pcm(samples);
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Pushes encoded bytes, appending decoded PCM to `output` and retrying backpressure.
    ///
    /// # Errors
    ///
    /// Returns a fatal decoder error.
    pub async fn push_into(
        &mut self,
        bytes: &[u8],
        output: &mut Vec<i16>,
    ) -> Result<(), TranscribeError> {
        self.push_with(bytes, |samples| output.extend(samples))
            .await
    }

    /// Returns the next decoded PCM chunk without waiting when none is buffered.
    ///
    /// # Errors
    ///
    /// Returns a decoder error reported by the background decode task.
    pub fn try_next_pcm(&mut self) -> Result<Option<Vec<i16>>, TranscribeError> {
        let Self {
            backend,
            buffered,
            buffered_samples,
            ..
        } = self;
        if let Some(result) = buffered.pop_front() {
            let samples = match result {
                Ok(samples) => samples,
                Err(error) => return Err(TranscribeError::new(error)),
            };
            *buffered_samples = buffered_samples.saturating_sub(samples.len());
            return Ok(Some(samples));
        }
        let receiver = match backend {
            StreamingBackend::Symphonia { receiver, .. }
            | StreamingBackend::Ffmpeg { receiver, .. } => receiver,
        };
        match receiver.try_recv() {
            Ok(Ok(samples)) => Ok(Some(samples)),
            Ok(Err(error)) => Err(TranscribeError::new(error)),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            | Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => Ok(None),
        }
    }

    /// Waits for the next decoded PCM chunk, returning `None` at end of stream.
    ///
    /// # Errors
    ///
    /// Returns a decoder error reported by the background decode task.
    pub async fn next_pcm(&mut self) -> Result<Option<Vec<i16>>, TranscribeError> {
        if let Some(samples) = self.try_next_pcm()? {
            return Ok(Some(samples));
        }
        let receiver = match &mut self.backend {
            StreamingBackend::Symphonia { receiver, .. }
            | StreamingBackend::Ffmpeg { receiver, .. } => receiver,
        };
        match receiver.recv().await {
            Some(Ok(samples)) => Ok(Some(samples)),
            Some(Err(error)) => Err(TranscribeError::new(error)),
            None => Ok(None),
        }
    }

    /// Signals end of input without collecting remaining decoded PCM.
    pub fn end_input(&mut self) {
        self.ended = true;
        match &mut self.backend {
            StreamingBackend::Symphonia { sender, .. }
            | StreamingBackend::Ffmpeg { sender, .. } => {
                *sender = None;
            }
        }
    }

    /// Signals end of input and collects all remaining PCM until the decoder exits.
    ///
    /// Prefer [`Self::end_input`] plus [`Self::next_pcm`] for streaming callers so
    /// remaining PCM is not collected into one buffer.
    ///
    /// # Errors
    ///
    /// Returns a decoder error reported by the background decode task.
    #[tracing::instrument(skip_all, level = "debug")]
    pub async fn finish(&mut self) -> Result<Vec<i16>, TranscribeError> {
        self.end_input();
        let mut output = Vec::new();
        while let Some(samples) = self.next_pcm().await? {
            output.extend(samples);
        }
        Ok(output)
    }

    /// Collects PCM produced so far, waiting briefly for available output.
    ///
    /// # Errors
    ///
    /// Returns a decoder error reported by the background decode task.
    #[tracing::instrument(skip_all, level = "trace", fields(wait_ms = wait.as_millis()))]
    pub async fn drain(&mut self, wait: std::time::Duration) -> Result<Vec<i16>, TranscribeError> {
        let mut output = Vec::new();
        while let Some(samples) = self.try_next_pcm()? {
            output.extend(samples);
        }
        let mut wait = wait;
        loop {
            let received = {
                let receiver = match &mut self.backend {
                    StreamingBackend::Symphonia { receiver, .. }
                    | StreamingBackend::Ffmpeg { receiver, .. } => receiver,
                };
                tokio::time::timeout(wait, receiver.recv()).await
            };
            match received {
                Ok(Some(Ok(samples))) => {
                    output.extend(samples);
                    wait = std::time::Duration::from_millis(5);
                }
                Ok(Some(Err(error))) => return Err(TranscribeError::new(error)),
                Ok(None) | Err(_) => break,
            }
        }
        Ok(output)
    }

    /// PCM samples currently held in the decoder's bounded output buffer.
    #[must_use]
    pub fn buffered_pcm_samples(&self) -> usize {
        self.buffered_samples
    }

    /// Largest PCM sample count observed in the decoder's bounded output buffer.
    #[must_use]
    pub fn peak_buffered_pcm_samples(&self) -> usize {
        self.peak_buffered_samples
    }
}

impl Drop for StreamingAudioDecoder {
    fn drop(&mut self) {
        if let StreamingBackend::Ffmpeg {
            child,
            writer,
            reader,
            ..
        } = &mut self.backend
        {
            let _ = child.start_kill();
            writer.abort();
            reader.abort();
        }
    }
}

struct ChannelReader {
    receiver: std::sync::Mutex<tokio::sync::mpsc::Receiver<Vec<u8>>>,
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
    tokio::sync::mpsc::Sender<Vec<u8>>,
    tokio::sync::mpsc::Receiver<Result<Vec<i16>, String>>,
);

fn start_symphonia_stream() -> Result<SymphoniaStream, String> {
    let (bytes_tx, bytes_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(DECODER_CHANNEL_CAPACITY);
    let (pcm_tx, pcm_rx) =
        tokio::sync::mpsc::channel::<Result<Vec<i16>, String>>(DECODER_CHANNEL_CAPACITY);
    std::thread::Builder::new()
        .name("sap-symphonia-stream".into())
        .spawn(move || {
            let result = decode_symphonia_stream(bytes_rx, &pcm_tx);
            if let Err(error) = result {
                let _ = pcm_tx.blocking_send(Err(error));
            }
        })
        .map_err(|error| format!("cannot start symphonia stream thread: {error}"))?;
    Ok((bytes_tx, pcm_rx))
}

fn decode_symphonia_stream(
    bytes_rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    pcm_tx: &tokio::sync::mpsc::Sender<Result<Vec<i16>, String>>,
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
    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(symphonia::core::errors::Error::IoError(error))
                if error.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(error) => return Err(format!("symphonia stream demux failed: {error}")),
        };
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
            let samples: Vec<i16> = std::mem::take(&mut input).into_iter().map(to_i16).collect();
            if pcm_tx.blocking_send(Ok(samples)).is_err() {
                return Ok(());
            }
        } else {
            if resampler.is_none() {
                resampler = Some(sinc_resampler(16_000.0 / f64::from(rate))?);
            }
            if let Some(resampler) = &mut resampler {
                let needed = resampler.input_frames_next();
                while input.len() >= needed {
                    let chunk: Vec<f32> = input.drain(..needed).collect();
                    let samples: Vec<i16> = process_resample_chunk(resampler, chunk, false)?
                        .into_iter()
                        .map(to_i16)
                        .collect();
                    if pcm_tx.blocking_send(Ok(samples)).is_err() {
                        return Ok(());
                    }
                }
            }
        }
    }
    if !input.is_empty()
        && rate != 0
        && rate != 16_000
        && let Some(resampler) = &mut resampler
    {
        let samples: Vec<i16> = process_resample_chunk(resampler, input, true)?
            .into_iter()
            .map(to_i16)
            .collect();
        let _ = pcm_tx.blocking_send(Ok(samples));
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
            model: ModelInfo::new("qwen3-asr", "1.7b").with_word_confidence(true),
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
        let word_confidence = self.model.word_confidence;
        self.model = ModelInfo::new(model, version).with_word_confidence(word_confidence);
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
    #[serde(default)]
    usage: Option<sap_telemetry::ModelUsageReport>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatMessage,
    #[serde(default)]
    logprobs: Vec<LogprobEntry>,
    #[serde(default)]
    finish_reason: Option<String>,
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

        let call = crate::telemetry::ModelCall::start(
            "transcribe",
            self.model.model.clone(),
            &self.base_url,
        );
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
        let request = call.attach(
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
        );
        let response = apply_bearer(request, self.token.as_deref())
            .send()
            .await
            .map_err(|error| TranscribeError::new(format!("primary ASR failed: {error}")))?;
        if !response.status().is_success() {
            let status = response.status();
            let usage = crate::telemetry::error_usage(response).await;
            call.fail_with_usage("http_status", usage);
            return Err(TranscribeError::new(format!(
                "primary ASR returned {status}"
            )));
        }
        let parsed: ChatResponse = response
            .json()
            .await
            .map_err(|error| TranscribeError::new(format!("invalid primary response: {error}")))?;
        let detected_language = parsed.language.as_deref().and_then(response_language);
        let language = detected_language
            .clone()
            .or_else(|| policy.language.clone());
        let language_source = if detected_language.is_some() {
            Some(LanguageSource::Detected)
        } else if language.is_some() {
            Some(LanguageSource::Caller)
        } else {
            None
        };
        let choice = parsed
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| TranscribeError::new("primary ASR returned no choices"))?;
        let truncated = choice
            .finish_reason
            .as_deref()
            .is_some_and(|reason| reason.eq_ignore_ascii_case("length"));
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
                confidence: confidences[index],
                estimated: true,
            })
            .collect::<Vec<_>>();
        let utterance_end = words.last().map_or(duration_ms, |word| word.end_ms);
        let mut transcript = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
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
                confidence_score: None,
                flag_reasons: Vec::new(),
                flagged_for_review: false,
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                echo: None,
                language: detected_language.or_else(|| policy.language.clone()),
                language_confidence: None,
                language_source,
            }],
            model_provenance: vec![self.model.provenance(
                ModelPurpose::Asr,
                ModelStatus::Succeeded,
                None,
            )],
            skipped_speaker_ids: Vec::new(),
            warnings: {
                let mut warnings = if truncated {
                    vec!["primary ASR output truncated at max_tokens".into()]
                } else {
                    Vec::new()
                };
                warnings.extend(expected_languages_ignored_warning("primary ASR", policy));
                warnings
            },
            languages: Vec::new(),
        };
        if let Some(utterance) = transcript.utterances.first_mut()
            && utterance.language.is_some()
        {
            utterance.language_confidence = Some(1.0);
        }
        transcript.update_language_summary();
        call.success_with_usage(
            crate::telemetry::audio_seconds(duration_ms)
                .or(parsed.usage.as_ref().and_then(|usage| usage.audio_seconds)),
            parsed.usage,
        );
        Ok(transcript)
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

fn primary_word_confidences(entries: &[LogprobEntry], word_count: usize) -> Vec<Option<f32>> {
    if word_count == 0 {
        return Vec::new();
    }
    let average = (!entries.is_empty()).then(|| {
        (entries.iter().map(|entry| entry.logprob.exp()).sum::<f64>() / entries.len() as f64) as f32
    });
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
        return vec![average; word_count];
    }
    groups
        .into_iter()
        .map(|(sum, count)| Some(((sum / f64::from(count)).exp()) as f32))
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
            .with_word_confidence(true)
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
        let word_confidence = self.model.word_confidence;
        self.model = ModelInfo::new(model, version).with_word_confidence(word_confidence);
        self
    }

    /// Declares whether the runtime emits calibrated word confidence.
    #[must_use]
    pub fn with_word_confidence(mut self, word_confidence: bool) -> Self {
        self.model = self.model.with_word_confidence(word_confidence);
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
    #[serde(default)]
    usage: Option<sap_telemetry::ModelUsageReport>,
}

#[derive(Deserialize)]
struct Token {
    #[serde(default)]
    text: String,
    #[serde(default)]
    confidence: Option<f64>,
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
        let call = crate::telemetry::ModelCall::start(
            "transcribe",
            self.model.model.clone(),
            &self.base_url,
        );
        let mut request = apply_bearer(
            call.attach(
                self.client
                    .post(format!("{}/asr", self.base_url))
                    .header("X-Language", policy.language.as_deref().unwrap_or("auto")),
            ),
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
            let status = response.status();
            let usage = crate::telemetry::error_usage(response).await;
            call.fail_with_usage("http_status", usage);
            return Err(TranscribeError::new(format!(
                "ASR service returned {status}"
            )));
        }
        let audio_seconds = wav_duration_ms(audio.bytes).and_then(crate::telemetry::audio_seconds);
        let parsed: Response = response
            .json()
            .await
            .map_err(|error| TranscribeError::new(format!("invalid ASR response: {error}")))?;

        let words = response_words(&parsed.tokens);
        let end_ms = wav_duration_ms(audio.bytes)
            .or_else(|| words.iter().map(|word| word.end_ms).max())
            .unwrap_or(0);
        let language = response_language(&parsed.language);
        let language_source = language.as_ref().map(|_| LanguageSource::Detected);
        let mut transcript = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: language.clone(),
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms,
                text: parsed.text,
                speaker: None,
                words,
                agreement_score: None,
                confidence_score: None,
                flag_reasons: Vec::new(),
                flagged_for_review: false,
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                echo: None,
                language: language.clone(),
                language_confidence: language.as_ref().map(|_| 1.0),
                language_source,
            }],
            model_provenance: vec![self.model.provenance(
                ModelPurpose::Asr,
                ModelStatus::Succeeded,
                None,
            )],
            skipped_speaker_ids: Vec::new(),
            warnings: unsupported_biasing_warnings(self.label, policy),
            languages: Vec::new(),
        };
        transcript.update_language_summary();
        call.success_with_usage(
            audio_seconds.or(parsed.usage.as_ref().and_then(|usage| usage.audio_seconds)),
            parsed.usage,
        );
        Ok(transcript)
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
        let call = crate::telemetry::ModelCall::start(
            "transcribe",
            self.model.model.clone(),
            &self.base_url,
        );
        let request = call.attach(
            self.client
                .post(format!("{}/asr/source", self.base_url))
                .header("X-Language", policy.language.as_deref().unwrap_or("auto"))
                .json(&json!({"url": url, "language": policy.language, "hints": policy.hints})),
        );
        let response = apply_bearer(request, self.token.as_deref())
            .send()
            .await
            .map_err(|error| TranscribeError::new(format!("source ASR failed: {error}")))?;
        if !response.status().is_success() {
            let status = response.status();
            let usage = crate::telemetry::error_usage(response).await;
            call.fail_with_usage("http_status", usage);
            return Err(TranscribeError::new(format!(
                "source ASR returned {status}"
            )));
        }
        let parsed: Response = response.json().await.map_err(|error| {
            TranscribeError::new(format!("invalid source ASR response: {error}"))
        })?;
        let words = response_words(&parsed.tokens);
        let end_ms = words.iter().map(|word| word.end_ms).max().unwrap_or(0);
        let language = response_language(&parsed.language);
        let language_source = language.as_ref().map(|_| LanguageSource::Detected);
        let mut transcript = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: language.clone(),
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms,
                text: parsed.text,
                speaker: None,
                words,
                agreement_score: None,
                confidence_score: None,
                flag_reasons: Vec::new(),
                flagged_for_review: false,
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                echo: None,
                language: language.clone(),
                language_confidence: language.as_ref().map(|_| 1.0),
                language_source,
            }],
            model_provenance: vec![self.model.provenance(
                ModelPurpose::Asr,
                ModelStatus::Succeeded,
                None,
            )],
            skipped_speaker_ids: Vec::new(),
            warnings: unsupported_biasing_warnings(self.label, policy),
            languages: Vec::new(),
        };
        transcript.update_language_summary();
        call.success_with_usage(
            (end_ms > 0)
                .then_some(end_ms as f64 / 1000.0)
                .or(parsed.usage.as_ref().and_then(|usage| usage.audio_seconds)),
            parsed.usage,
        );
        Ok(transcript)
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
    let mut words: Vec<(Word, u32, u32)> = Vec::new();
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
            && let Some((word, count, known_count)) = words.last_mut()
        {
            word.text.push_str(trimmed);
            word.end_ms = word.end_ms.max(end_ms);
            *count += 1;
            if let Some(confidence) = token.confidence {
                let current = word.confidence.unwrap_or(0.0) * *known_count as f32;
                *known_count += 1;
                word.confidence = Some((current + confidence as f32) / *known_count as f32);
            }
            continue;
        }
        boundary = false;
        words.push((
            Word {
                id: uuid::Uuid::new_v4(),
                start_ms,
                end_ms,
                text: trimmed.to_owned(),
                confidence: token.confidence.map(|confidence| confidence as f32),
                estimated: false,
            },
            1,
            u32::from(token.confidence.is_some()),
        ));
    }
    words.into_iter().map(|(word, _, _)| word).collect()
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
        assert!(policy.align_words);
        assert!(policy.speaker_labels.is_none());
        assert!(policy.channel_speakers.is_none());

        let policy: TranscribePolicy = serde_json::from_value(serde_json::json!({
            "speaker_labels": {"alice": "Clinician"},
            "replace_labels_in_transcript": false,
            "align_words": false
        }))
        .unwrap();
        assert!(!policy.replace_labels_in_transcript);
        assert!(!policy.align_words);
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
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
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
                    confidence_score: None,
                    flag_reasons: Vec::new(),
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
        assert_eq!(
            primary.models(),
            vec![ModelInfo::new("qwen3-asr", "1.7b").with_word_confidence(true)]
        );
        assert_eq!(
            primary
                .with_model("custom-qwen", "2.0")
                .with_manifest_id("manifest-qwen")
                .models(),
            vec![
                ModelInfo::new("custom-qwen", "2.0")
                    .with_manifest_id("manifest-qwen")
                    .with_word_confidence(true)
            ]
        );
        let tertiary = TertiaryHttpTranscriber::new("http://example.invalid");
        assert_eq!(
            tertiary.models(),
            vec![ModelInfo::new("parakeet-tdt", "0.6b-v3-int8").with_word_confidence(true)]
        );
        assert!(
            !SecondaryHttpTranscriber::new("http://example.invalid").models()[0].word_confidence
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
            confidence_score: None,
            flag_reasons: Vec::new(),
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
            confidence_score: None,
            flag_reasons: Vec::new(),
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
            confidence_score: None,
            flag_reasons: Vec::new(),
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
            confidence_score: None,
            flag_reasons: Vec::new(),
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
            confidence_score: None,
            flag_reasons: Vec::new(),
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
            confidence_score: None,
            flag_reasons: Vec::new(),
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
        assert!((f64::from(confidence[0].unwrap()) - (0.8_f64 * 0.6).sqrt()).abs() < 1e-5);
        assert!((f64::from(confidence[1].unwrap()) - 0.5).abs() < 1e-5);
        let fallback = primary_word_confidences(&entries[..1], 2);
        assert!((f64::from(fallback[0].unwrap()) - 0.8).abs() < 1e-5);
        assert_eq!(fallback[0], fallback[1]);
        assert!(primary_word_confidences(&[], 2).iter().all(Option::is_none));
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
    async fn primary_client_warns_when_finish_reason_is_length() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{
                    "message": {"content": "hello"},
                    "logprobs": [{"logprob": -0.1}],
                    "finish_reason": "length"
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
        assert!(
            transcript
                .warnings
                .iter()
                .any(|warning| warning.contains("truncated"))
        );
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
    async fn primary_client_sets_utterance_language_metadata() {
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
        assert_eq!(transcript.utterances[0].language.as_deref(), Some("fr"));
        assert_eq!(
            transcript.utterances[0].language_source,
            Some(sap_domain::LanguageSource::Detected)
        );
        assert_eq!(transcript.utterances[0].language_confidence, Some(1.0));
        assert_eq!(transcript.languages, vec!["fr".to_owned()]);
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

    #[test]
    fn expected_languages_policy_validation_accepts_known_codes_and_rejects_unknown() {
        assert!(
            validate_policy_json(&serde_json::json!({"expected_languages": ["en", "es"]})).is_ok()
        );
        let mut aliased = serde_json::json!({
            "expected_languages": ["iw", "EN-us", "es_MX", "he", "fil", "fr", "FR"]
        });
        normalize_policy_json(&mut aliased).unwrap();
        assert_eq!(
            aliased["expected_languages"],
            serde_json::json!(["he", "en", "es", "tl", "fr"])
        );
        let mut invalid = serde_json::json!({"expected_languages": ["en", "xx"]});
        assert!(normalize_policy_json(&mut invalid).is_err());
        assert!(
            validate_policy_json(&serde_json::json!({"expected_languages": ["en-US", "es_MX"]}))
                .is_ok()
        );
        for invalid in [
            serde_json::json!({"expected_languages": []}),
            serde_json::json!({"expected_languages": ["en", "xx"]}),
            serde_json::json!({"expected_languages": ["e!"]}),
            serde_json::json!({"expected_languages": [" en "]}),
            serde_json::json!({"expected_languages": ["a".repeat(33)]}),
        ] {
            let error = validate_policy_json(&invalid).unwrap_err();
            assert!(
                error.contains("expected_languages"),
                "{error} for {invalid}"
            );
        }
        let too_many = serde_json::json!({
            "expected_languages": vec!["en".to_owned(); MAX_EXPECTED_LANGUAGES + 1]
        });
        let error = validate_policy_json(&too_many).unwrap_err();
        assert!(error.contains("at most"), "{error}");

        let precedence = TranscribePolicy {
            language: Some("fr".into()),
            expected_languages: Some(vec!["en".into()]),
            ..TranscribePolicy::default()
        };
        assert_eq!(precedence.effective_expected_languages(), None);
        assert!(!precedence.has_expected_languages());
        assert_eq!(
            expected_languages_ignored_warning("test", &precedence),
            None
        );
        assert!(
            expected_languages_ignored_warning(
                "test",
                &TranscribePolicy {
                    expected_languages: Some(vec!["en".into()]),
                    ..TranscribePolicy::default()
                }
            )
            .is_some_and(|warning| warning.contains("does not support expected_languages"))
        );
        let list_only = TranscribePolicy {
            expected_languages: Some(vec!["en".into(), "es".into()]),
            ..TranscribePolicy::default()
        };
        assert_eq!(
            list_only.effective_expected_languages(),
            Some(&["en".to_owned(), "es".to_owned()][..])
        );
        assert!(list_only.has_expected_languages());
    }

    #[test]
    fn ignored_biasing_warnings_never_echo_terms_and_are_not_duplicated() {
        let secret_term = "secret-keyterm";
        let secret_prompt = "secret prompt";
        let policy = TranscribePolicy {
            keyterms: Some(vec![KeytermEntry::Plain(secret_term.into())]),
            prompt: Some(secret_prompt.into()),
            ..TranscribePolicy::default()
        };
        let mut transcript = Transcript {
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            languages: Vec::new(),
            utterances: Vec::new(),
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            invented_text_removed: Default::default(),
        };
        append_keyterm_and_prompt_ignored_warnings(&mut transcript, "live streaming", &policy);
        append_keyterm_and_prompt_ignored_warnings(&mut transcript, "live streaming", &policy);
        assert_eq!(
            transcript.warnings,
            vec![
                "live streaming does not support keyterm biasing; keyterms ignored".to_owned(),
                "live streaming does not support prompts; prompt ignored".to_owned(),
            ]
        );
        for warning in &transcript.warnings {
            assert!(!warning.contains(secret_term));
            assert!(!warning.contains(secret_prompt));
        }
        assert_eq!(
            keyterm_ignored_warning(
                "model",
                &TranscribePolicy {
                    keyterms: None,
                    ..TranscribePolicy::default()
                }
            ),
            None
        );
        assert_eq!(
            prompt_ignored_warning(
                "model",
                &TranscribePolicy {
                    prompt: Some("   ".into()),
                    ..TranscribePolicy::default()
                }
            ),
            None
        );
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
                    expected_languages: Some(vec!["en".into(), "es".into()]),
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
                "secondary ASR does not support expected_languages; expected_languages ignored"
                    .to_owned(),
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
                confidence: Some(1.0),
                start: 0.0,
                end: 0.2,
            },
            Token {
                text: "hen".into(),
                confidence: Some(1.0),
                start: 0.2,
                end: 0.4,
            },
            Token {
                text: " you".into(),
                confidence: Some(1.0),
                start: 0.4,
                end: 0.6,
            },
            Token {
                text: ",".into(),
                confidence: Some(1.0),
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
                confidence: Some(1.0),
                start: 0.0,
                end: 0.2,
            },
            Token {
                text: " ".into(),
                confidence: Some(1.0),
                start: 0.2,
                end: 0.3,
            },
            Token {
                text: "8".into(),
                confidence: Some(1.0),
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
                confidence: Some(1.0),
                start: 0.0,
                end: 0.2,
            },
            Token {
                text: " you".into(),
                confidence: Some(1.0),
                start: 0.2,
                end: 0.4,
            },
            Token {
                text: ".".into(),
                confidence: Some(1.0),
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
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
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
                    confidence_score: None,
                    flag_reasons: Vec::new(),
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
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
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
                    confidence_score: None,
                    flag_reasons: Vec::new(),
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
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 5);
        assert_eq!(transcript.utterances.len(), 3);
        assert_eq!(stages.len(), 4);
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
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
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
                    confidence_score: None,
                    flag_reasons: Vec::new(),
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
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 4);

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
            8,
            "changed model identity must not reuse saved windows"
        );
    }

    #[tokio::test]
    async fn diarization_failure_resumes_before_asr() {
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
        assert_eq!(asr_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(diarize_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(stages.len(), 0, "failed diarization saves nothing");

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
        assert_eq!(asr_calls.load(std::sync::atomic::Ordering::SeqCst), 4);
        assert_eq!(diarize_calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(
            transcript.utterances[0].speaker.as_ref().unwrap().id,
            "speaker_00"
        );
        assert_eq!(stages.len(), 5);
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
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                language_evidence: None,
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
                    confidence_score: None,
                    flag_reasons: Vec::new(),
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
        let one: Vec<i16> = sap_audio::io::generate_speech_like(16_000, 1.0)
            .into_iter()
            .map(|sample| (sample * 32767.0) as i16)
            .collect();
        one.into_iter().cycle().take(16_000 * seconds).collect()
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
        let result = ChunkedTranscriber::new(Box::new(multi), 10_000)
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
        assert!((result.utterances[0].start_ms as i64 - 1_000).abs() <= 100);
        assert_eq!(result.utterances[1].text, "hello");
        assert!((result.utterances[1].start_ms as i64 - 3_000).abs() <= 100);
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
        assert!((result.utterances[0].start_ms as i64 - 1_000).abs() <= 100);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    fn noise_pcm(ms: usize, level_db: f32, seed: &mut u32) -> Vec<i16> {
        let count = ms * 16;
        let rms = 10_f32.powf(level_db / 20.0);
        let scale = rms * 3_f32.sqrt() * 32_767.0;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 17;
            *seed ^= *seed << 5;
            let unit = (*seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
            out.push(
                (unit * scale)
                    .round()
                    .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16,
            );
        }
        out
    }

    fn noisy_phrase_pcm(ms: usize) -> Vec<i16> {
        let mut seed = 41;
        let mut pcm = noise_pcm(600, -35.0, &mut seed);
        pcm.extend(noise_pcm(ms, -30.0, &mut seed));
        pcm.extend(noise_pcm(600, -35.0, &mut seed));
        pcm
    }

    #[tokio::test]
    async fn second_check_transcribes_noisy_speech_and_marks_uncertain() {
        let pcm = noisy_phrase_pcm(400);
        let wav = pcm16k_to_wav(&pcm).unwrap();
        let (inner, calls) = stub(vec!["hello"], Some("en"), Some(QWEN3_LANGUAGES));
        let result = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(result.utterances.len(), 1);
        assert_eq!(result.utterances[0].text, "hello");
        assert!(result.utterances[0].flagged_for_review);
        assert!(
            result.utterances[0]
                .flag_reasons
                .contains(&sap_domain::FlagReason::UncertainSpeechDetection)
        );
        assert!(result.skipped_audio_ms > 0);
        assert!(result.skipped_audio_ms < 1_600);
        assert_eq!(result.speech_disagreements.len(), 1);
        let range = result.speech_disagreements[0];
        assert!(range.start_ms >= 500 && range.start_ms <= 800, "{range:?}");
        assert!(range.end_ms - range.start_ms >= 300, "{range:?}");
        assert!(result.second_check_model_ms.is_some());
    }

    #[tokio::test]
    async fn second_check_recovers_quiet_gap_after_earshot_speech() {
        let mut pcm = speech_pcm(1);
        pcm.extend(noise_pcm(500, -35.0, &mut 43));
        pcm.extend(noise_pcm(400, -30.0, &mut 43));
        pcm.extend(noise_pcm(500, -35.0, &mut 43));
        let wav = pcm16k_to_wav(&pcm).unwrap();
        let (inner, calls) = stub(vec!["hello"], Some("en"), Some(QWEN3_LANGUAGES));
        let result = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(!result.utterances.is_empty());
        assert!(result.utterances.iter().any(|utterance| {
            utterance.flagged_for_review
                && utterance
                    .flag_reasons
                    .contains(&sap_domain::FlagReason::UncertainSpeechDetection)
        }));
        assert_eq!(result.speech_disagreements.len(), 1);
        assert!(result.speech_disagreements[0].start_ms >= 1_000);
        assert!(result.second_check_model_ms.is_some());
    }

    #[tokio::test]
    async fn second_check_recovers_short_reply_in_gap_after_earshot_speech() {
        let mut pcm = speech_pcm(1);
        pcm.extend(noise_pcm(500, -35.0, &mut 45));
        pcm.extend(noise_pcm(400, -30.0, &mut 45));
        pcm.extend(noise_pcm(500, -35.0, &mut 45));
        let wav = pcm16k_to_wav(&pcm).unwrap();
        let (inner, calls) = stub(vec!["yes"], Some("en"), Some(QWEN3_LANGUAGES));
        let result = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(
            result
                .utterances
                .iter()
                .any(|utterance| utterance.text.contains("yes"))
        );
    }

    #[tokio::test]
    async fn second_check_does_not_duplicate_fully_earshot_covered_speech() {
        let wav = pcm16k_to_wav(&speech_pcm(1)).unwrap();
        let (inner, calls) = stub(vec!["hello"], Some("en"), Some(QWEN3_LANGUAGES));
        let result = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(result.utterances.len(), 1);
        assert!(!result.utterances[0].flagged_for_review);
        assert!(result.speech_disagreements.is_empty());
        assert_eq!(result.second_check_model_ms, None);
    }

    #[tokio::test]
    async fn second_check_drops_stock_phrase_only_when_earshot_heard_nothing() {
        let pcm = noisy_phrase_pcm(400);
        let wav = pcm16k_to_wav(&pcm).unwrap();
        let (inner, calls) = stub(vec!["Thank", "you."], Some("en"), Some(QWEN3_LANGUAGES));
        let result = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(result.utterances.is_empty());
        assert!(result.skipped_audio_ms >= 1_500);
        assert_eq!(result.speech_disagreements.len(), 1);
        assert!(result.second_check_model_ms.is_some());
    }

    #[tokio::test]
    async fn second_check_keeps_plausible_okay_reply_and_flags_it() {
        let pcm = noisy_phrase_pcm(400);
        let wav = pcm16k_to_wav(&pcm).unwrap();
        let (inner, calls) = stub(vec!["Okay."], Some("en"), Some(QWEN3_LANGUAGES));
        let result = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(result.utterances.len(), 1);
        assert_eq!(result.utterances[0].text, "Okay.");
        assert!(result.utterances[0].flagged_for_review);
        assert!(
            result.utterances[0]
                .flag_reasons
                .contains(&sap_domain::FlagReason::UncertainSpeechDetection)
        );
    }

    #[tokio::test]
    async fn earshot_speech_keeps_stock_phrase_and_unchanged_flags() {
        let wav = pcm16k_to_wav(&speech_pcm(1)).unwrap();
        let (inner, calls) = stub(vec!["Thank", "you."], Some("en"), Some(QWEN3_LANGUAGES));
        let result = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(result.utterances.len(), 1);
        assert_eq!(result.utterances[0].text, "Thank you.");
        assert!(!result.utterances[0].flagged_for_review);
        assert!(
            !result.utterances[0]
                .flag_reasons
                .contains(&sap_domain::FlagReason::UncertainSpeechDetection)
        );
        assert!(result.speech_disagreements.is_empty());
        assert_eq!(result.second_check_model_ms, None);
    }

    #[tokio::test]
    async fn second_check_rejects_noise_typing_and_knocks() {
        let mut seed = 43;
        let steady = noise_pcm(2_000, -35.0, &mut seed);
        let mut typing = noise_pcm(500, -35.0, &mut seed);
        for _ in 0..30 {
            typing.extend(noise_pcm(40, -10.0, &mut seed));
            typing.extend(noise_pcm(60, -35.0, &mut seed));
        }
        typing.extend(noise_pcm(500, -35.0, &mut seed));
        let mut knock = noise_pcm(600, -35.0, &mut seed);
        knock.extend(noise_pcm(150, -30.0, &mut seed));
        knock.extend(noise_pcm(600, -35.0, &mut seed));
        let mut quiet = noise_pcm(800, -62.0, &mut seed);
        quiet.extend(noise_pcm(600, -20.0, &mut seed));
        quiet.extend(noise_pcm(800, -62.0, &mut seed));
        for (label, pcm) in [
            ("steady", steady),
            ("typing", typing),
            ("knock", knock),
            ("quiet", quiet),
        ] {
            let wav = pcm16k_to_wav(&pcm).unwrap();
            let (inner, calls) = stub(vec!["hello"], Some("en"), Some(QWEN3_LANGUAGES));
            let result = ChunkedTranscriber::new(Box::new(inner), 30_000)
                .transcribe(
                    AudioInput {
                        bytes: &wav,
                        media_type: "audio/wav",
                    },
                    &TranscribePolicy::default(),
                )
                .await
                .unwrap();
            assert_eq!(
                calls.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "{label} should not be transcribed"
            );
            assert!(result.utterances.is_empty(), "{label}");
            assert!(result.speech_disagreements.is_empty(), "{label}");
            assert!(result.skipped_audio_ms >= 1_300, "{label}");
        }
    }

    #[tokio::test]
    async fn second_check_keeps_short_yes_and_no_replies() {
        for text in ["yes", "no"] {
            let pcm = noisy_phrase_pcm(400);
            let wav = pcm16k_to_wav(&pcm).unwrap();
            let (inner, calls) = stub(vec![text], Some("en"), Some(QWEN3_LANGUAGES));
            let result = ChunkedTranscriber::new(Box::new(inner), 30_000)
                .transcribe(
                    AudioInput {
                        bytes: &wav,
                        media_type: "audio/wav",
                    },
                    &TranscribePolicy::default(),
                )
                .await
                .unwrap();
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1, "{text}");
            assert_eq!(result.utterances.len(), 1, "{text}");
            assert_eq!(result.utterances[0].text, text);
        }
    }

    #[tokio::test]
    async fn second_check_thresholds_are_configurable() {
        let mut seed = 47;
        let mut pcm = noise_pcm(800, -60.0, &mut seed);
        pcm.extend(noise_pcm(400, -55.0, &mut seed));
        pcm.extend(noise_pcm(800, -60.0, &mut seed));
        let wav = pcm16k_to_wav(&pcm).unwrap();
        let audio = AudioInput {
            bytes: &wav,
            media_type: "audio/wav",
        };
        let (inner, calls) = stub(vec!["hello"], Some("en"), Some(QWEN3_LANGUAGES));
        let default = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .transcribe(audio, &TranscribePolicy::default())
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(default.utterances.is_empty());

        let (inner, calls) = stub(vec!["hello"], Some("en"), Some(QWEN3_LANGUAGES));
        let configured = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .with_second_check(LoudnessConfig {
                raised_floor_db: -70.0,
                ..Default::default()
            })
            .transcribe(audio, &TranscribePolicy::default())
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(configured.utterances.len(), 1);
    }

    #[tokio::test]
    async fn review_flag_wrapper_preserves_uncertain_speech_detection() {
        let pcm = noisy_phrase_pcm(400);
        let wav = pcm16k_to_wav(&pcm).unwrap();
        let (inner, _) = stub(vec!["hello"], Some("en"), Some(QWEN3_LANGUAGES));
        let transcriber = ReviewFlagTranscriber::new(
            Box::new(ChunkedTranscriber::new(Box::new(inner), 30_000)),
            ConfidenceConfig::default(),
        );
        let result = transcriber
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        let utterance = &result.utterances[0];
        assert!(utterance.flagged_for_review);
        assert!(
            utterance
                .flag_reasons
                .contains(&sap_domain::FlagReason::UncertainSpeechDetection)
        );
    }

    #[tokio::test]
    async fn chunked_transcriber_reports_skipped_silence_around_earshot_speech() {
        let mut pcm = silence_pcm(1);
        pcm.extend(speech_pcm(1));
        pcm.extend(silence_pcm(1));
        let wav = pcm16k_to_wav(&pcm).unwrap();
        let (inner, calls) = stub(vec!["hello"], Some("en"), Some(QWEN3_LANGUAGES));
        let result = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(
            result.skipped_audio_ms >= 1_500,
            "{}",
            result.skipped_audio_ms
        );
        assert!(result.speech_disagreements.is_empty());
        assert_eq!(result.second_check_model_ms, None);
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

    struct LowConfidenceTranscriber;

    #[async_trait::async_trait]
    impl Transcriber for LowConfidenceTranscriber {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            Ok(Transcript {
                language_evidence: None,
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                status: TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 1_000,
                    text: "hello brave world".into(),
                    speaker: None,
                    words: vec![
                        Word {
                            id: uuid::Uuid::new_v4(),
                            start_ms: 0,
                            end_ms: 300,
                            text: "hello".into(),
                            confidence: Some(0.95),
                            estimated: false,
                        },
                        Word {
                            id: uuid::Uuid::new_v4(),
                            start_ms: 300,
                            end_ms: 600,
                            text: "brave".into(),
                            confidence: Some(0.2),
                            estimated: false,
                        },
                        Word {
                            id: uuid::Uuid::new_v4(),
                            start_ms: 600,
                            end_ms: 900,
                            text: "world".into(),
                            confidence: Some(0.2),
                            estimated: false,
                        },
                    ],
                    agreement_score: None,
                    confidence_score: None,
                    flagged_for_review: false,
                    flag_reasons: Vec::new(),
                    contested_spans: Vec::new(),
                    keyterms: Vec::new(),
                    language: Some("en".into()),
                    language_confidence: Some(1.0),
                    language_source: Some(LanguageSource::Detected),
                    echo: None,
                }],
                model_provenance: vec![ModelProvenance {
                    model: "qwen3-asr".into(),
                    version: "1.7b".into(),
                    purpose: ModelPurpose::Asr,
                    status: ModelStatus::Succeeded,
                    error: None,
                    manifest_id: None,
                }],
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            })
        }

        fn models(&self) -> Vec<ModelInfo> {
            vec![ModelInfo::new("qwen3-asr", "1.7b").with_word_confidence(true)]
        }
    }

    #[tokio::test]
    async fn review_flag_wrapper_flags_direct_single_model_output() {
        let transcriber = ReviewFlagTranscriber::new(
            Box::new(LowConfidenceTranscriber),
            ConfidenceConfig::default(),
        );
        let audio = AudioInput {
            bytes: &[],
            media_type: "audio/wav",
        };
        let result = transcriber
            .transcribe(audio, &TranscribePolicy::default())
            .await
            .unwrap();
        let utterance = &result.utterances[0];
        assert_eq!(utterance.agreement_score, None);
        assert!(utterance.confidence_score.unwrap() < 0.6);
        assert!(utterance.flagged_for_review);
        assert_eq!(
            utterance.flag_reasons,
            vec![sap_domain::FlagReason::LowWordConfidence]
        );
        assert_eq!(utterance.contested_spans.len(), 1);

        let lenient = transcriber
            .transcribe(
                audio,
                &TranscribePolicy {
                    qa_flag_threshold: Some(0.1),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(!lenient.utterances[0].flagged_for_review);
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

    fn speech_pcm_ms(ms: usize) -> Vec<i16> {
        let one: Vec<i16> = sap_audio::io::generate_speech_like(16_000, 1.0)
            .into_iter()
            .map(|sample| (sample * 32767.0) as i16)
            .collect();
        one.into_iter().cycle().take(16 * ms).collect()
    }

    fn silence_pcm_ms(ms: usize) -> Vec<i16> {
        vec![0; 16 * ms]
    }

    struct SegmentLanguageStub {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        languages: Vec<Option<&'static str>>,
        recorded: std::sync::Arc<std::sync::Mutex<Vec<i16>>>,
        fail_at: Option<usize>,
    }

    impl SegmentLanguageStub {
        fn new(
            languages: Vec<Option<&'static str>>,
            recorded: std::sync::Arc<std::sync::Mutex<Vec<i16>>>,
            fail_at: Option<usize>,
        ) -> Self {
            Self {
                calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                languages,
                recorded,
                fail_at,
            }
        }
    }

    #[async_trait::async_trait]
    impl Transcriber for SegmentLanguageStub {
        async fn transcribe(
            &self,
            audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail_at == Some(call) {
                return Err(TranscribeError("asr segment failed".into()));
            }
            let samples: Vec<i16> = hound::WavReader::new(Cursor::new(audio.bytes))
                .unwrap()
                .samples::<i16>()
                .collect::<Result<_, _>>()
                .unwrap();
            self.recorded.lock().unwrap().extend_from_slice(&samples);
            let duration_ms = samples.len() as u64 * 1000 / 16_000;
            let language = self.languages.get(call).copied().flatten();
            let language = language.map(str::to_owned);
            Ok(Transcript {
                language_evidence: None,
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                status: TranscriptStatus::Final,
                language: language.clone(),
                languages: language.clone().into_iter().collect(),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: duration_ms,
                    text: format!("part-{call}"),
                    speaker: None,
                    words: vec![Word {
                        id: uuid::Uuid::new_v4(),
                        start_ms: 0,
                        end_ms: duration_ms,
                        text: format!("part-{call}"),
                        confidence: Some(1.0),
                        estimated: false,
                    }],
                    agreement_score: None,
                    confidence_score: None,
                    flag_reasons: Vec::new(),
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
            })
        }

        fn model_identity(&self) -> Value {
            json!({"kind": "segment-language-stub"})
        }
    }

    async fn transcribe_with_segments(
        pcm: &[i16],
        window_ms: u64,
        languages: Vec<Option<&'static str>>,
    ) -> (
        Transcript,
        std::sync::Arc<std::sync::Mutex<Vec<i16>>>,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let wav = pcm16k_to_wav(pcm).unwrap();
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let stub = SegmentLanguageStub::new(languages, recorded.clone(), None);
        let calls = stub.calls.clone();
        let transcript = ChunkedTranscriber::new(Box::new(stub), window_ms)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        (transcript, recorded, calls)
    }

    #[tokio::test]
    async fn chunked_transcriber_switches_language_and_summarizes_by_spoken_time() {
        let mut pcm = speech_pcm(4);
        pcm.extend(silence_pcm(2));
        pcm.extend(speech_pcm(4));
        pcm.extend(silence_pcm(2));
        pcm.extend(speech_pcm(4));
        let (transcript, _, calls) =
            transcribe_with_segments(&pcm, 30_000, vec![Some("en"), Some("fr"), Some("en")]).await;
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert_eq!(transcript.utterances.len(), 3);
        assert_eq!(transcript.utterances[0].language.as_deref(), Some("en"));
        assert_eq!(transcript.utterances[1].language.as_deref(), Some("fr"));
        assert_eq!(transcript.utterances[2].language.as_deref(), Some("en"));
        for utterance in &transcript.utterances {
            assert_eq!(
                utterance.language_source,
                Some(sap_domain::LanguageSource::Detected)
            );
            assert!(utterance.language_confidence.is_some());
        }
        assert_eq!(
            transcript.utterances[0].start_ms, 0,
            "first utterance starts at the beginning"
        );
        assert!((transcript.utterances[1].start_ms as i64 - 6_000).abs() <= 300);
        assert!((transcript.utterances[2].start_ms as i64 - 12_000).abs() <= 300);
        assert_eq!(transcript.language.as_deref(), Some("en"));
        assert_eq!(transcript.languages, vec!["en".to_owned(), "fr".to_owned()]);
    }

    #[tokio::test]
    async fn chunked_transcriber_marks_caller_language_source() {
        let pcm = speech_pcm(4);
        let wav = pcm16k_to_wav(&pcm).unwrap();
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let stub = SegmentLanguageStub::new(vec![Some("fr")], recorded, None);
        let transcript = ChunkedTranscriber::new(Box::new(stub), 30_000)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy {
                    language: Some("en-US".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(transcript.utterances.len(), 1);
        assert_eq!(transcript.utterances[0].language.as_deref(), Some("en"));
        assert_eq!(transcript.utterances[0].language_confidence, Some(1.0));
        assert_eq!(
            transcript.utterances[0].language_source,
            Some(sap_domain::LanguageSource::Caller)
        );
        assert_eq!(transcript.language.as_deref(), Some("en"));
        assert_eq!(transcript.languages, vec!["en".to_owned()]);
    }

    #[tokio::test]
    async fn chunked_transcriber_single_language_joins_chunks() {
        let pcm = speech_pcm(12);
        let (transcript, _, calls) =
            transcribe_with_segments(&pcm, 30_000, vec![Some("en"), Some("en")]).await;
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(transcript.utterances.len(), 1);
        assert_eq!(transcript.utterances[0].text, "part-0 part-1");
        assert_eq!(transcript.utterances[0].start_ms, 0);
        assert_eq!(transcript.utterances[0].end_ms, 12_000);
        assert_eq!(
            transcript.utterances[0].language_source,
            Some(sap_domain::LanguageSource::Detected)
        );
        assert_eq!(transcript.language.as_deref(), Some("en"));
        assert_eq!(transcript.languages, vec!["en".to_owned()]);
    }

    #[tokio::test]
    async fn chunked_transcriber_very_short_reply_inherits_neighbour_language() {
        let mut pcm = speech_pcm(4);
        pcm.extend(silence_pcm(2));
        pcm.extend(speech_pcm_ms(500));
        pcm.extend(silence_pcm(2));
        pcm.extend(speech_pcm(4));
        let (transcript, _, calls) =
            transcribe_with_segments(&pcm, 30_000, vec![Some("en"), Some("fr"), Some("en")]).await;
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert_eq!(transcript.utterances.len(), 3);
        assert_eq!(transcript.utterances[1].text, "part-1");
        assert_eq!(transcript.utterances[1].language.as_deref(), Some("en"));
        assert_eq!(
            transcript.utterances[1].language_source,
            Some(sap_domain::LanguageSource::Inherited)
        );
        assert_eq!(
            transcript.utterances[0].language_source,
            Some(sap_domain::LanguageSource::Detected)
        );
        assert_eq!(transcript.language.as_deref(), Some("en"));
        assert_eq!(transcript.languages, vec!["en".to_owned()]);
    }

    #[tokio::test]
    async fn chunked_transcriber_handles_long_silences_without_model_calls() {
        let mut pcm = silence_pcm(10);
        pcm.extend(speech_pcm(1));
        pcm.extend(silence_pcm(10));
        pcm.extend(speech_pcm(1));
        pcm.extend(silence_pcm(10));
        let (transcript, _, calls) =
            transcribe_with_segments(&pcm, 30_000, vec![Some("en"), Some("en")]).await;
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(transcript.utterances.len(), 2);
        assert!((transcript.utterances[0].start_ms as i64 - 10_000).abs() <= 100);
        assert!((transcript.utterances[0].end_ms as i64 - 11_000).abs() <= 100);
        assert!((transcript.utterances[1].start_ms as i64 - 21_000).abs() <= 100);
        assert!((transcript.utterances[1].end_ms as i64 - 22_000).abs() <= 100);
    }

    #[tokio::test]
    async fn chunked_transcriber_keeps_contiguous_audio_at_segment_edges() {
        let pcm = speech_pcm(24);
        let (transcript, recorded, calls) =
            transcribe_with_segments(&pcm, 30_000, vec![Some("en"), Some("en"), Some("en")]).await;
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert_eq!(transcript.utterances.len(), 1);
        assert_eq!(transcript.utterances[0].end_ms, 24_000);
        assert_eq!(
            transcript
                .utterances
                .iter()
                .flat_map(|utterance| utterance.words.iter())
                .map(|word| word.end_ms)
                .max(),
            Some(24_000)
        );
        let recorded = recorded.lock().unwrap();
        let mut recorded_offset = 0usize;
        let mut covered_until = 0u64;
        let mut stitched = Vec::new();
        for word in &transcript.utterances[0].words {
            assert!(
                word.start_ms <= covered_until,
                "gap before chunk at {}ms",
                word.start_ms
            );
            let chunk_samples = usize::try_from((word.end_ms - word.start_ms) * 16).unwrap();
            let chunk = &recorded[recorded_offset..recorded_offset + chunk_samples];
            recorded_offset += chunk_samples;
            let skip_samples =
                usize::try_from(covered_until.saturating_sub(word.start_ms) * 16).unwrap();
            stitched.extend_from_slice(&chunk[skip_samples..]);
            covered_until = word.end_ms;
        }
        assert_eq!(recorded_offset, recorded.len());
        assert_eq!(covered_until, 24_000);
        assert_eq!(stitched.len(), pcm.len());
        assert!(
            stitched
                .iter()
                .zip(&pcm)
                .all(|(got, want)| (*got as i32 - *want as i32).abs() <= 2),
            "overlapping chunks must cover the recording contiguously"
        );
    }

    #[tokio::test]
    async fn old_asr_window_results_are_not_reused() {
        let stages = MemoryStageStore::default();
        let old = Transcript {
            language_evidence: None,
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            languages: vec!["en".into()],
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 500,
                text: "old-window".into(),
                speaker: None,
                words: Vec::new(),
                agreement_score: None,
                confidence_score: None,
                flag_reasons: Vec::new(),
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
        };
        let wav = chunked_audio();
        let audio = AudioInput {
            bytes: &wav,
            media_type: "audio/wav",
        };
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let stub =
            SegmentLanguageStub::new(vec![Some("en"), Some("en"), Some("en")], recorded, None);
        let calls = stub.calls.clone();
        let transcriber = ChunkedTranscriber::new(Box::new(stub), 1000);
        stages
            .save_stage(
                "asr_window",
                0,
                &json!({"asr": transcriber.model_identity()}),
                &serde_json::to_value(&old).unwrap(),
            )
            .await
            .unwrap();
        let transcript = transcriber
            .transcribe_tracked(audio, &TranscribePolicy::default(), Some(&stages))
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 4);
        assert!(
            transcript
                .utterances
                .iter()
                .all(|utterance| !utterance.text.contains("old-window"))
        );
        assert_eq!(stages.len(), 5);
    }

    #[test]
    fn speech_segmenter_bounds_audio_over_two_hours() {
        let max_chunk_ms = MAX_DETECTION_CHUNK_MS;
        let mut segmenter = SpeechSegmenter::new(max_chunk_ms, &[]);
        let speech = speech_pcm(4);
        let mut chunks = Vec::new();
        let mut max_buffered = 0;
        for second in 0..7_500_u64 {
            let block: &[i16] = if second % 60 < 4 {
                let offset = usize::try_from(second % 60).unwrap() * 16_000;
                &speech[offset..offset + 16_000]
            } else {
                &ZERO_BLOCK
            };
            chunks.extend(segmenter.push(block));
            max_buffered = max_buffered.max(segmenter.buffered_samples());
        }
        chunks.extend(segmenter.finish());
        assert!(max_buffered <= usize::try_from(max_chunk_ms * 16).unwrap() + 16_000);
        assert_eq!(chunks.len(), 125);
        let mut previous_end = 0_u64;
        for chunk in &chunks {
            assert!(chunk.start_ms >= previous_end);
            assert!(chunk.end_ms > chunk.start_ms);
            assert!(
                (3_800..=4_100).contains(&(chunk.end_ms - chunk.start_ms)),
                "each sparse speech region stays intact: {}..{}",
                chunk.start_ms,
                chunk.end_ms
            );
            previous_end = chunk.end_ms;
        }
        assert!(chunks.last().unwrap().end_ms <= 7_500_000);
    }

    static ZERO_BLOCK: [i16; 16_000] = [0; 16_000];
    struct BoundaryAsrStub {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        chunk_lengths: std::sync::Arc<std::sync::Mutex<Vec<usize>>>,
        languages: Vec<Option<&'static str>>,
    }

    #[async_trait::async_trait]
    impl Transcriber for BoundaryAsrStub {
        async fn transcribe(
            &self,
            audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let samples: Vec<i16> = hound::WavReader::new(Cursor::new(audio.bytes))
                .unwrap()
                .samples::<i16>()
                .collect::<Result<_, _>>()
                .unwrap();
            self.chunk_lengths.lock().unwrap().push(samples.len());
            let duration_ms = samples.len() as u64 * 1000 / 16_000;
            let language = self.languages.get(call).copied().flatten();
            let language = language.map(str::to_owned);
            Ok(Transcript {
                language_evidence: None,
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                status: TranscriptStatus::Final,
                language: language.clone(),
                languages: language.clone().into_iter().collect(),
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: duration_ms,
                    text: format!("chunk-{call}"),
                    speaker: None,
                    words: Vec::new(),
                    agreement_score: None,
                    confidence_score: None,
                    flag_reasons: Vec::new(),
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
            })
        }

        fn model_identity(&self) -> Value {
            json!({"kind": "boundary-asr-stub"})
        }
    }

    struct BoundaryDiarizer;

    #[async_trait::async_trait]
    impl Diarizer for BoundaryDiarizer {
        async fn diarize(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Vec<DiarizationTurn>, TranscribeError> {
            Ok(vec![
                DiarizationTurn {
                    start_ms: 0,
                    end_ms: 1_000,
                    speaker: "speaker_0".into(),
                },
                DiarizationTurn {
                    start_ms: 1_000,
                    end_ms: 3_000,
                    speaker: "speaker_1".into(),
                },
            ])
        }
    }

    #[tokio::test]
    async fn processing_pipeline_splits_chunks_at_speaker_changes() {
        let pcm = speech_pcm(3);
        let wav = pcm16k_to_wav(&pcm).unwrap();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let chunk_lengths = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let pipeline = ProcessingPipeline::new(
            Box::new(ChunkedTranscriber::new(
                Box::new(BoundaryAsrStub {
                    calls: calls.clone(),
                    chunk_lengths: chunk_lengths.clone(),
                    languages: vec![Some("en"), Some("en")],
                }),
                30_000,
            )),
            Some(Box::new(BoundaryDiarizer)),
        );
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
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "speaker change must split the speech chunk"
        );
        let lengths = chunk_lengths.lock().unwrap().clone();
        assert_eq!(lengths.len(), 2);
        assert!(
            (lengths[0] as i64 - 16_000).abs() <= 512,
            "first speaker chunk: {}",
            lengths[0]
        );
        assert!(
            (lengths[1] as i64 - 32_000).abs() <= 512,
            "second speaker chunk: {}",
            lengths[1]
        );
        assert_eq!(transcript.utterances.len(), 2);
        assert_eq!(
            transcript.utterances[0].speaker.as_ref().unwrap().id,
            "speaker_0"
        );
        assert_eq!(
            transcript.utterances[1].speaker.as_ref().unwrap().id,
            "speaker_1"
        );
    }

    #[test]
    fn assign_speakers_preserves_utterance_language_fields() {
        let mut utterances = vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 2_000,
            text: "hello world".into(),
            speaker: None,
            words: vec![
                Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: 900,
                    text: "hello".into(),
                    confidence: Some(1.0),
                    estimated: false,
                },
                Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 1_100,
                    end_ms: 2_000,
                    text: " world".into(),
                    confidence: Some(1.0),
                    estimated: false,
                },
            ],
            agreement_score: None,
            confidence_score: Some(0.4),
            flag_reasons: vec![sap_domain::FlagReason::LowWordConfidence],
            flagged_for_review: true,
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            language: Some("fr".into()),
            language_confidence: Some(0.75),
            language_source: Some(sap_domain::LanguageSource::Detected),
            echo: None,
        }];
        assign_speakers(
            &mut utterances,
            &[
                DiarizationTurn {
                    start_ms: 0,
                    end_ms: 1_000,
                    speaker: "speaker_0".into(),
                },
                DiarizationTurn {
                    start_ms: 1_000,
                    end_ms: 2_000,
                    speaker: "speaker_1".into(),
                },
            ],
        );
        assert_eq!(utterances.len(), 2);
        for utterance in &utterances {
            assert_eq!(utterance.language.as_deref(), Some("fr"));
            assert_eq!(utterance.language_confidence, Some(0.75));
            assert_eq!(
                utterance.language_source,
                Some(sap_domain::LanguageSource::Detected)
            );
            assert_eq!(utterance.confidence_score, Some(0.4));
            assert_eq!(
                utterance.flag_reasons,
                vec![sap_domain::FlagReason::LowWordConfidence]
            );
            assert!(utterance.flagged_for_review);
        }
    }
    #[test]
    fn speech_segmenter_push_size_independent_at_onset() {
        let mut pcm = silence_pcm(1);
        pcm.extend(speech_pcm(4));
        pcm.extend(silence_pcm(1));
        let whole = {
            let mut segmenter = SpeechSegmenter::new(10_000, &[]);
            let mut chunks = segmenter.push(&pcm);
            chunks.extend(segmenter.finish());
            chunks
        };
        assert!(!whole.is_empty());
        let mut split = {
            let mut segmenter = SpeechSegmenter::new(10_000, &[]);
            let mut chunks = Vec::new();
            for chunk in pcm.chunks(127) {
                chunks.extend(segmenter.push(chunk));
            }
            chunks.extend(segmenter.finish());
            chunks
        };
        assert_eq!(split.len(), whole.len());
        for (left, right) in split.iter().zip(&whole) {
            assert_eq!(left.start_ms, right.start_ms);
            assert_eq!(left.end_ms, right.end_ms);
            assert_eq!(left.pcm, right.pcm);
        }
        split.clear();
    }

    #[test]
    fn speech_segmenter_splits_large_single_push_at_max_chunk() {
        let max_ms = 2_000;
        let mut pcm = speech_pcm(8);
        pcm.extend(silence_pcm(1));
        let mut segmenter = SpeechSegmenter::new(max_ms, &[]);
        let mut chunks = segmenter.push(&pcm);
        chunks.extend(segmenter.finish());
        assert!(chunks.len() >= 4, "expected splits: {}", chunks.len());
        let max_samples = usize::try_from(ms_to_samples(max_ms)).unwrap();
        for chunk in &chunks {
            assert!(
                chunk.pcm.len() <= max_samples,
                "chunk {} samples",
                chunk.pcm.len()
            );
            assert!(chunk.end_ms - chunk.start_ms <= max_ms);
        }
        for pair in chunks.windows(2) {
            assert!(
                pair[1].start_ms <= pair[0].end_ms,
                "continuous chunks may overlap but must not gap: {:?}",
                pair.iter()
                    .map(|chunk| (chunk.start_ms, chunk.end_ms))
                    .collect::<Vec<_>>()
            );
            assert!(
                pair[0].end_ms - pair[1].start_ms <= max_ms / 4,
                "overlap is bounded for small windows"
            );
        }
    }

    #[test]
    fn speech_segmenter_preserves_exact_pcm_at_speaker_cut() {
        let pcm = speech_pcm(4);
        let mut segmenter = SpeechSegmenter::new(10_000, &[1_500]);
        let mut chunks = Vec::new();
        for chunk in pcm.chunks(3_333) {
            chunks.extend(segmenter.push(chunk));
        }
        chunks.extend(segmenter.finish());
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].end_ms, 1_500);
        let joined: Vec<i16> = chunks
            .iter()
            .flat_map(|chunk| chunk.pcm.iter().copied())
            .collect();
        assert_eq!(joined, pcm);
    }

    #[test]
    fn speech_segmenter_joins_short_pauses_into_three_second_chunks() {
        let mut pcm = Vec::new();
        for cycle in 0..5 {
            pcm.extend(speech_pcm_ms(2_700));
            pcm.extend(silence_pcm_ms(500));
            if cycle == 4 {
                pcm.extend(silence_pcm_ms(1_200));
            }
        }
        let mut segmenter = SpeechSegmenter::new(MAX_DETECTION_CHUNK_MS, &[]);
        let mut chunks = segmenter.push(&pcm);
        chunks.extend(segmenter.finish());
        assert!(
            chunks.len() >= 2,
            "expected grouped chunks: {}",
            chunks.len()
        );
        for chunk in &chunks[..chunks.len() - 1] {
            assert!(
                chunk.end_ms - chunk.start_ms >= MIN_DETECTION_CHUNK_MS,
                "non-last chunk too short: {}..{}",
                chunk.start_ms,
                chunk.end_ms
            );
            let cut_sample = usize::try_from(chunk.end_ms * 16).unwrap();
            let window = &pcm[cut_sample.saturating_sub(160)..cut_sample.saturating_add(160)];
            let rms = (window
                .iter()
                .map(|sample| {
                    let value = f64::from(*sample) / 32768.0;
                    value * value
                })
                .sum::<f64>()
                / window.len().max(1) as f64)
                .sqrt();
            assert!(
                rms < 0.05,
                "chunk cut at {}ms was inside speech (rms {rms})",
                chunk.end_ms
            );
        }
    }

    #[test]
    fn speech_segmenter_cuts_at_quiet_window_before_limit() {
        let mut pcm = speech_pcm(12);
        let dip_start = 7_000 * 16;
        let dip_end = (7_000 + 160) * 16;
        pcm[dip_start..dip_end].fill(0);
        let mut segmenter = SpeechSegmenter::new(MAX_DETECTION_CHUNK_MS, &[]);
        let mut chunks = segmenter.push(&pcm);
        chunks.extend(segmenter.finish());
        assert_eq!(chunks.len(), 2);
        assert!(
            (7_000..=7_300).contains(&chunks[0].end_ms),
            "expected cut in quiet window, got {}",
            chunks[0].end_ms
        );
        assert!(chunks[0].end_ms < MAX_DETECTION_CHUNK_MS);
        assert_eq!(chunks[0].end_ms, chunks[1].start_ms);
    }

    #[test]
    fn speech_segmenter_finds_quietest_cut_in_last_few_seconds() {
        let mut segmenter = SpeechSegmenter::new(MAX_DETECTION_CHUNK_MS, &[]);
        let samples = usize::try_from(12_000 * 16).unwrap();
        segmenter.buffer = vec![8_000_i16; samples];
        segmenter.buffer_start_sample = 0;
        segmenter.stream_samples = samples as u64;
        let early_quiet = 2_000 * 16;
        let late_quiet = 7_000 * 16;
        let window = usize::try_from(QUIET_CUT_WINDOW_MS * 16).unwrap();
        segmenter.buffer[early_quiet..early_quiet + window].fill(0);
        segmenter.buffer[late_quiet..late_quiet + window].fill(0);
        let cut = segmenter
            .find_quiet_cut(0, ms_to_samples(MAX_DETECTION_CHUNK_MS))
            .expect("quiet window near limit");
        assert!(
            cut >= ms_to_samples(7_000) && cut <= ms_to_samples(7_200),
            "expected late quiet cut, got {cut}"
        );
        assert_eq!(
            segmenter.find_quiet_cut(0, ms_to_samples(MAX_DETECTION_CHUNK_MS)),
            Some(cut)
        );
        segmenter.buffer.fill(8_000);
        assert_eq!(
            segmenter.find_quiet_cut(0, ms_to_samples(MAX_DETECTION_CHUNK_MS)),
            None
        );
    }

    #[test]
    fn speech_segmenter_overlap_covers_continuous_audio_without_loss() {
        let pcm = speech_pcm(24);
        let mut segmenter = SpeechSegmenter::new(MAX_DETECTION_CHUNK_MS, &[]);
        let mut chunks = segmenter.push(&pcm);
        chunks.extend(segmenter.finish());
        assert!(chunks.len() >= 2);
        let mut covered_until = chunks[0].start_ms;
        let mut stitched = Vec::new();
        for (index, chunk) in chunks.iter().enumerate() {
            assert!(chunk.end_ms - chunk.start_ms <= MAX_DETECTION_CHUNK_MS);
            assert!(chunk.start_ms <= covered_until, "gap before chunk {index}");
            let skip_ms = covered_until.saturating_sub(chunk.start_ms);
            let skip_samples = usize::try_from(skip_ms * 16).unwrap();
            assert!(skip_samples <= chunk.pcm.len());
            stitched.extend_from_slice(&chunk.pcm[skip_samples..]);
            covered_until = chunk.end_ms;
        }
        assert_eq!(covered_until, 24_000);
        let expected_len = usize::try_from(24_000 * 16).unwrap();
        assert_eq!(stitched.len(), expected_len);
        assert!(
            stitched
                .iter()
                .zip(&pcm)
                .all(|(left, right)| (*left as i32 - *right as i32).abs() <= 2)
        );
    }

    struct TimedWordStub {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Transcriber for TimedWordStub {
        async fn transcribe(
            &self,
            audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let samples: Vec<i16> = hound::WavReader::new(Cursor::new(audio.bytes))
                .unwrap()
                .samples::<i16>()
                .collect::<Result<_, _>>()
                .unwrap();
            let duration_ms = samples.len() as u64 * 1000 / 16_000;
            let words: Vec<Word> = (0..duration_ms)
                .step_by(1_000)
                .map(|start_ms| Word {
                    id: uuid::Uuid::new_v4(),
                    start_ms,
                    end_ms: (start_ms + 1_000).min(duration_ms),
                    text: format!("word-{}", start_ms / 1_000),
                    confidence: Some(1.0),
                    estimated: false,
                })
                .collect();
            let text = words
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            Ok(Transcript {
                language_evidence: None,
                invented_text_removed: Default::default(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                status: TranscriptStatus::Final,
                language: Some("en".into()),
                languages: vec!["en".into()],
                utterances: vec![Utterance {
                    id: uuid::Uuid::new_v4(),
                    start_ms: 0,
                    end_ms: duration_ms,
                    text,
                    speaker: None,
                    words,
                    agreement_score: None,
                    confidence_score: None,
                    flag_reasons: Vec::new(),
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
                warnings: vec![format!("stub-{call}")],
            })
        }
    }

    #[tokio::test]
    async fn chunked_transcriber_deduplicates_overlapping_words() {
        let pcm = speech_pcm(12);
        let wav = pcm16k_to_wav(&pcm).unwrap();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let transcript = ChunkedTranscriber::new(
            Box::new(TimedWordStub {
                calls: calls.clone(),
            }),
            30_000,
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
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(transcript.utterances.len(), 1);
        let words = &transcript.utterances[0].words;
        assert_eq!(words.len(), 12, "overlap words must be deduplicated");
        for (index, word) in words.iter().enumerate() {
            assert_eq!(word.start_ms, index as u64 * 1_000);
            assert_eq!(word.end_ms, (index as u64 + 1) * 1_000);
        }
    }

    #[tokio::test]
    async fn caller_language_skips_detection_chunks() {
        let pcm = speech_pcm(12);
        let wav = pcm16k_to_wav(&pcm).unwrap();
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let transcript = ChunkedTranscriber::new(
            Box::new(SegmentLanguageStub {
                calls: calls.clone(),
                languages: vec![Some("en")],
                recorded,
                fail_at: None,
            }),
            30_000,
        )
        .transcribe(
            AudioInput {
                bytes: &wav,
                media_type: "audio/wav",
            },
            &TranscribePolicy {
                language: Some("en".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "caller language should build a single segment up to the configured maximum"
        );
        assert_eq!(transcript.utterances.len(), 1);
        assert_eq!(transcript.utterances[0].end_ms, 12_000);
    }

    #[tokio::test]
    async fn chunked_transcriber_all_silence_makes_no_model_calls() {
        let pcm = silence_pcm(10);
        let (transcript, _, calls) = transcribe_with_segments(&pcm, 30_000, vec![Some("en")]).await;
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(transcript.utterances.is_empty());
        assert_eq!(transcript.language, None);
        assert!(transcript.languages.is_empty());
    }

    #[tokio::test]
    async fn speaker_boundaries_invalidate_saved_segment_results() {
        let stages = MemoryStageStore::default();
        let wav = chunked_audio();
        let audio = AudioInput {
            bytes: &wav,
            media_type: "audio/wav",
        };
        let policy = TranscribePolicy::default();
        // Build directly so the call counter is retained.
        let first_recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let first_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let first = ChunkedTranscriber::new(
            Box::new(SegmentLanguageStub {
                calls: first_calls.clone(),
                languages: vec![Some("en"); 8],
                recorded: first_recorded,
                fail_at: None,
            }),
            1_000,
        );
        first
            .transcribe_with_boundaries(audio, &policy, Some(&stages), &[500])
            .await
            .unwrap();
        let calls_after_first = first_calls.load(std::sync::atomic::Ordering::SeqCst);
        assert!(calls_after_first > 0);

        let same_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let same = ChunkedTranscriber::new(
            Box::new(SegmentLanguageStub {
                calls: same_calls.clone(),
                languages: vec![Some("en"); 8],
                recorded: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                fail_at: None,
            }),
            1_000,
        );
        same.transcribe_with_boundaries(audio, &policy, Some(&stages), &[500])
            .await
            .unwrap();
        assert_eq!(same_calls.load(std::sync::atomic::Ordering::SeqCst), 0);

        let other_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let other = ChunkedTranscriber::new(
            Box::new(SegmentLanguageStub {
                calls: other_calls.clone(),
                languages: vec![Some("en"); 8],
                recorded: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                fail_at: None,
            }),
            1_000,
        );
        other
            .transcribe_with_boundaries(audio, &policy, Some(&stages), &[1_500])
            .await
            .unwrap();
        assert!(other_calls.load(std::sync::atomic::Ordering::SeqCst) > 0);
    }

    #[test]
    fn merge_segment_utterances_remaps_keyterms() {
        let first = Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 500,
            text: "hello".into(),
            speaker: None,
            words: Vec::new(),
            agreement_score: None,
            confidence_score: Some(0.8),
            flag_reasons: vec![sap_domain::FlagReason::LowWordConfidence],
            flagged_for_review: true,
            contested_spans: Vec::new(),
            keyterms: vec![sap_domain::KeytermMatch {
                key: "hello".into(),
                value: "hello".into(),
                start_index: 0,
                end_index: 5,
                confidence: 1.0,
                replaced: false,
            }],
            language: Some("en".into()),
            language_confidence: Some(1.0),
            language_source: Some(sap_domain::LanguageSource::Detected),
            echo: None,
        };
        let second = Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 500,
            end_ms: 1_000,
            text: "world".into(),
            speaker: None,
            words: Vec::new(),
            agreement_score: None,
            confidence_score: Some(0.5),
            flag_reasons: vec![sap_domain::FlagReason::Repetition],
            flagged_for_review: false,
            contested_spans: Vec::new(),
            keyterms: vec![sap_domain::KeytermMatch {
                key: "world".into(),
                value: "world".into(),
                start_index: 0,
                end_index: 5,
                confidence: 1.0,
                replaced: false,
            }],
            language: Some("en".into()),
            language_confidence: Some(1.0),
            language_source: Some(sap_domain::LanguageSource::Detected),
            echo: None,
        };
        let merged = merge_segment_utterances(vec![first, second]).unwrap();
        assert_eq!(merged.text, "hello world");
        assert_eq!(merged.keyterms.len(), 2);
        assert_eq!(
            (merged.keyterms[1].start_index, merged.keyterms[1].end_index),
            (6, 11)
        );
        let start = usize::try_from(merged.keyterms[1].start_index).unwrap();
        let end = usize::try_from(merged.keyterms[1].end_index).unwrap();
        let slice: String = merged.text.chars().skip(start).take(end - start).collect();
        assert_eq!(slice, "world");
        assert_eq!(merged.confidence_score, Some(0.5));
        assert!(merged.flagged_for_review);
        assert_eq!(
            merged.flag_reasons,
            vec![
                sap_domain::FlagReason::LowWordConfidence,
                sap_domain::FlagReason::Repetition
            ]
        );
    }

    #[tokio::test]
    async fn chunked_transcriber_filters_prompt_echo_segments_and_counts_them() {
        let wav = pcm16k_to_wav(&speech_pcm(1)).unwrap();
        let (inner, _) = stub(vec!["alpha", "alpha"], Some("en"), Some(QWEN3_LANGUAGES));
        let policy = TranscribePolicy {
            keyterms: Some(vec![sap_domain::KeytermEntry::Plain("alpha".into())]),
            ..TranscribePolicy::default()
        };
        let result = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &policy,
            )
            .await
            .unwrap();
        assert_eq!(result.utterances.len(), 1);
        assert!(result.utterances[0].text.is_empty());
        assert!(result.utterances[0].flagged_for_review);
        assert!(
            result.utterances[0]
                .flag_reasons
                .contains(&sap_domain::FlagReason::PromptEcho)
        );
        assert_eq!(result.invented_text_removed.prompt_echo, 1);
    }

    #[tokio::test]
    async fn chunked_transcriber_filter_can_be_disabled() {
        let wav = pcm16k_to_wav(&speech_pcm(1)).unwrap();
        let (inner, _) = stub(vec!["alpha", "alpha"], Some("en"), Some(QWEN3_LANGUAGES));
        let policy = TranscribePolicy {
            keyterms: Some(vec![sap_domain::KeytermEntry::Plain("alpha".into())]),
            ..TranscribePolicy::default()
        };
        let result = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .with_invented_text_filter(false)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &policy,
            )
            .await
            .unwrap();
        assert_eq!(result.utterances[0].text, "alpha alpha");
        assert!(result.invented_text_removed.is_empty());
    }
    #[tokio::test]
    async fn no_speech_audio_evaluation_reports_text_before_and_after_filter() {
        let pcm = noisy_phrase_pcm(400);
        let wav = pcm16k_to_wav(&pcm).unwrap();
        let audio = AudioInput {
            bytes: &wav,
            media_type: "audio/wav",
        };
        let report = |label: &str, before: &str, after: &str, reason| {
            (
                label.to_owned(),
                before.to_owned(),
                after.to_owned(),
                reason,
            )
        };

        let policy = TranscribePolicy {
            keyterms: Some(vec![sap_domain::KeytermEntry::Plain("alpha".into())]),
            ..TranscribePolicy::default()
        };
        let (inner, _) = stub(vec!["alpha", "alpha"], Some("en"), Some(QWEN3_LANGUAGES));
        let before = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .with_invented_text_filter(false)
            .transcribe(audio, &policy)
            .await
            .unwrap();
        let (inner, _) = stub(vec!["alpha", "alpha"], Some("en"), Some(QWEN3_LANGUAGES));
        let after = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .transcribe(audio, &policy)
            .await
            .unwrap();
        let echo = report(
            "prompt_echo",
            &before.utterances[0].text,
            &after.utterances[0].text,
            after.utterances[0].flag_reasons[0],
        );
        assert_eq!(echo.1, "alpha alpha");
        assert_eq!(echo.2, "");
        assert_eq!(echo.3, sap_domain::FlagReason::PromptEcho);
        assert!(before.invented_text_removed.is_empty());
        assert_eq!(after.invented_text_removed.prompt_echo, 1);

        let words = vec!["Hello.", "Subtitles", "by", "the", "Amara.org", "community"];
        let (inner, _) = stub(words.clone(), Some("en"), Some(QWEN3_LANGUAGES));
        let before = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .with_invented_text_filter(false)
            .transcribe(audio, &TranscribePolicy::default())
            .await
            .unwrap();
        let (inner, _) = stub(words, Some("en"), Some(QWEN3_LANGUAGES));
        let after = ChunkedTranscriber::new(Box::new(inner), 30_000)
            .transcribe(audio, &TranscribePolicy::default())
            .await
            .unwrap();
        let credit = report(
            "subtitle_credit",
            &before.utterances[0].text,
            &after.utterances[0].text,
            after.utterances[0].flag_reasons[0],
        );
        assert_eq!(credit.1, "Hello. Subtitles by the Amara.org community");
        assert_eq!(credit.2, "Hello.");
        assert_eq!(credit.3, sap_domain::FlagReason::SubtitleCredit);
        assert_eq!(after.invented_text_removed.subtitle_credit, 1);
    }
    #[test]
    fn finalize_segment_preserves_prompt_echo_tombstone_order() {
        let make_utterance = |start_ms: u64, end_ms: u64, text: &str, echo: bool| {
            let mut utterance = Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms,
                end_ms,
                text: text.into(),
                speaker: None,
                words: Vec::new(),
                agreement_score: None,
                confidence_score: None,
                flag_reasons: Vec::new(),
                flagged_for_review: false,
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                language: None,
                language_confidence: None,
                language_source: None,
                echo: None,
            };
            if echo {
                utterance.flagged_for_review = true;
                utterance
                    .flag_reasons
                    .push(sap_domain::FlagReason::PromptEcho);
            }
            utterance
        };
        let make_chunk = |start_ms: u64, end_ms: u64, utterance: Utterance| ChunkResult {
            start_ms,
            end_ms,
            transcript: Transcript {
                language_evidence: None,
                invented_text_removed: if start_ms == 1_000 {
                    sap_domain::InventedTextRemovals {
                        prompt_echo: 1,
                        subtitle_credit: 0,
                    }
                } else {
                    sap_domain::InventedTextRemovals::default()
                },
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                status: TranscriptStatus::Final,
                language: Some("en".into()),
                utterances: vec![utterance],
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                languages: Vec::new(),
            },
        };
        let mut chunks = vec![
            make_chunk(0, 1_000, make_utterance(0, 1_000, "before", false)),
            make_chunk(1_000, 2_000, make_utterance(1_000, 2_000, "", true)),
            make_chunk(2_000, 3_000, make_utterance(2_000, 3_000, "after", false)),
        ];
        let assignments = vec![
            Some(LanguageAssignment {
                language: Some("en".into()),
                confidence: Some(1.0),
                source: Some(LanguageSource::Detected),
            });
            3
        ];
        let mut utterances = Vec::new();
        finalize_segment(&mut chunks, &assignments, &[0, 1, 2], &mut utterances);
        let texts: Vec<&str> = utterances.iter().map(|u| u.text.as_str()).collect();
        assert_eq!(texts, vec!["before", "", "after"]);
        let starts: Vec<u64> = utterances.iter().map(|u| u.start_ms).collect();
        assert_eq!(starts, vec![0, 1_000, 2_000]);
    }
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct ProbeBatch {
        markers: Vec<i16>,
        samples: Vec<usize>,
        languages: Vec<Option<String>>,
        keyterms: Vec<Vec<String>>,
    }

    #[derive(Default)]
    struct ProbeState {
        batches: Vec<ProbeBatch>,
        calls: std::collections::HashMap<i16, usize>,
    }

    struct BatchProbe {
        state: std::sync::Arc<std::sync::Mutex<ProbeState>>,
        fail_markers: Vec<i16>,
        oom_markers: Vec<i16>,
        oom_over: Option<usize>,
        delays_ms: std::collections::HashMap<i16, u64>,
    }

    impl BatchProbe {
        fn new() -> (Self, std::sync::Arc<std::sync::Mutex<ProbeState>>) {
            let state = std::sync::Arc::new(std::sync::Mutex::new(ProbeState::default()));
            (
                Self {
                    state: state.clone(),
                    fail_markers: Vec::new(),
                    oom_markers: Vec::new(),
                    oom_over: None,
                    delays_ms: std::collections::HashMap::new(),
                },
                state,
            )
        }
    }

    fn wav_marker_and_samples(bytes: &[u8]) -> (i16, usize) {
        let mut reader = hound::WavReader::new(std::io::Cursor::new(bytes)).unwrap();
        let samples: Vec<i16> = reader.samples::<i16>().map(Result::unwrap).collect();
        (samples.first().copied().unwrap_or(0), samples.len())
    }

    #[async_trait]
    impl Transcriber for BatchProbe {
        async fn transcribe(
            &self,
            audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            let (marker, _) = wav_marker_and_samples(audio.bytes);
            let results = self
                .transcribe_batch(
                    &[AudioInput {
                        bytes: audio.bytes,
                        media_type: audio.media_type,
                    }],
                    &TranscribePolicy::default(),
                )
                .await;
            let _ = marker;
            results.into_iter().next().unwrap()
        }

        async fn transcribe_batch(
            &self,
            clips: &[AudioInput<'_>],
            policy: &TranscribePolicy,
        ) -> Vec<Result<Transcript, TranscribeError>> {
            let decoded: Vec<(i16, usize)> = clips
                .iter()
                .map(|clip| wav_marker_and_samples(clip.bytes))
                .collect();
            let markers: Vec<i16> = decoded.iter().map(|(marker, _)| *marker).collect();
            let samples: Vec<usize> = decoded.iter().map(|(_, samples)| *samples).collect();
            let languages: Vec<Option<String>> =
                markers.iter().map(|_| policy.language.clone()).collect();
            let keyterms: Vec<Vec<String>> = markers
                .iter()
                .map(|_| expand_keyterms(policy.keyterms.as_deref()).unwrap_or_default())
                .collect();
            {
                let mut state = self.state.lock().unwrap();
                state.batches.push(ProbeBatch {
                    markers: markers.clone(),
                    samples,
                    languages,
                    keyterms,
                });
                for marker in &markers {
                    *state.calls.entry(*marker).or_insert(0) += 1;
                }
            }
            let delay = markers
                .iter()
                .filter_map(|marker| self.delays_ms.get(marker).copied())
                .max()
                .unwrap_or(0);
            if delay > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            }
            let over_limit = self.oom_over.is_some_and(|max| clips.len() > max);
            markers
                .into_iter()
                .map(|marker| {
                    if self.fail_markers.contains(&marker) {
                        return Err(TranscribeError::new(format!("segment {marker} failed")));
                    }
                    if over_limit || (self.oom_markers.contains(&marker) && clips.len() > 1) {
                        return Err(TranscribeError::new(
                            "CUDA out of memory while allocating batch",
                        ));
                    }
                    Ok(Transcript {
                        language_evidence: None,
                        status: TranscriptStatus::Final,
                        language: policy.language.clone(),
                        utterances: vec![Utterance {
                            id: uuid::Uuid::new_v4(),
                            start_ms: 0,
                            end_ms: 500,
                            text: format!("seg-{marker}"),
                            speaker: None,
                            words: Vec::new(),
                            agreement_score: None,
                            confidence_score: None,
                            flagged_for_review: false,
                            flag_reasons: Vec::new(),
                            contested_spans: Vec::new(),
                            keyterms: Vec::new(),
                            echo: None,
                            language: policy.language.clone(),
                            language_confidence: None,
                            language_source: None,
                        }],
                        model_provenance: Vec::new(),
                        skipped_speaker_ids: Vec::new(),
                        warnings: Vec::new(),
                        skipped_audio_ms: 0,
                        speech_disagreements: Vec::new(),
                        second_check_model_ms: None,
                        invented_text_removed: Default::default(),
                        languages: Vec::new(),
                    })
                })
                .collect()
        }
    }

    fn test_segment(index: i64, start_ms: u64, samples: usize, marker: i16) -> AsrSegment {
        AsrSegment {
            index,
            start_ms,
            end_ms: start_ms + (samples as u64 * 1000 / 16_000),
            pcm: vec![marker; samples],
        }
    }

    #[tokio::test]
    async fn chunked_batching_transcribes_segments_in_parallel_and_preserves_order() {
        let (mut probe, state) = BatchProbe::new();
        probe.delays_ms.insert(1, 30);
        probe.delays_ms.insert(3, 10);
        let transcriber = ChunkedTranscriber::with_batching(
            Box::new(probe),
            1000,
            BatchConfig {
                batch_size: 3,
                batch_wait_ms: 50,
                max_parallel_segments: 3,
                ..BatchConfig::default()
            },
        );
        let segments = vec![
            test_segment(0, 0, 16_000, 1),
            test_segment(1, 1000, 16_000, 2),
            test_segment(2, 2000, 16_000, 3),
        ];
        let transcript = transcriber
            .transcribe_segments(segments, &TranscribePolicy::default(), None)
            .await
            .unwrap();
        let texts: Vec<&str> = transcript
            .utterances
            .iter()
            .map(|utterance| utterance.text.as_str())
            .collect();
        assert_eq!(texts, vec!["seg-1", "seg-2", "seg-3"]);
        let starts: Vec<u64> = transcript
            .utterances
            .iter()
            .map(|utterance| utterance.start_ms)
            .collect();
        assert_eq!(starts, vec![0, 1000, 2000]);
        let state = state.lock().unwrap();
        assert_eq!(state.batches.len(), 1, "all three segments share one batch");
        assert_eq!(state.batches[0].markers.len(), 3);
    }

    #[tokio::test]
    async fn chunked_batching_groups_similar_length_segments() {
        let (probe, state) = BatchProbe::new();
        let transcriber = ChunkedTranscriber::with_batching(
            Box::new(probe),
            1000,
            BatchConfig {
                batch_size: 4,
                batch_wait_ms: 50,
                max_parallel_segments: 4,
                ..BatchConfig::default()
            },
        );
        let segments = vec![
            test_segment(0, 0, 16_000, 1),
            test_segment(1, 1000, 160_000, 2),
            test_segment(2, 11_000, 16_000, 3),
            test_segment(3, 12_000, 160_000, 4),
        ];
        transcriber
            .transcribe_segments(segments, &TranscribePolicy::default(), None)
            .await
            .unwrap();
        let state = state.lock().unwrap();
        assert_eq!(state.batches.len(), 2);
        for batch in &state.batches {
            let first = batch.samples[0];
            assert!(
                batch.samples.iter().all(|samples| *samples == first),
                "batch mixed different clip lengths: {:?}",
                batch.samples
            );
        }
        let mut short: Vec<i16> = state
            .batches
            .iter()
            .filter(|batch| batch.samples[0] == 16_000)
            .flat_map(|batch| batch.markers.clone())
            .collect();
        short.sort_unstable();
        assert_eq!(short, vec![1, 3]);
    }

    #[tokio::test]
    async fn chunked_batching_retries_only_oom_failed_clips_and_reduces_limit() {
        let (mut probe, state) = BatchProbe::new();
        probe.oom_markers.push(2);
        let transcriber = ChunkedTranscriber::with_batching(
            Box::new(probe),
            1000,
            BatchConfig {
                batch_size: 4,
                batch_wait_ms: 50,
                max_parallel_segments: 4,
                ..BatchConfig::default()
            },
        );
        let first = transcriber
            .transcribe_segments(
                vec![
                    test_segment(0, 0, 16_000, 1),
                    test_segment(1, 1000, 16_000, 2),
                    test_segment(2, 2000, 16_000, 3),
                    test_segment(3, 3000, 16_000, 4),
                ],
                &TranscribePolicy::default(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(first.utterances.len(), 4);
        {
            let state = state.lock().unwrap();
            assert_eq!(state.calls.get(&1), Some(&1));
            assert_eq!(state.calls.get(&2), Some(&2), "only OOM clip retried");
            assert_eq!(state.calls.get(&3), Some(&1));
            assert_eq!(state.calls.get(&4), Some(&1));
        }
        let metrics = transcriber.batch_metrics();
        assert!(metrics.oom_retries_total >= 1);
        assert_eq!(metrics.max_observed_batch_size, 4);

        let start = state.lock().unwrap().batches.len();
        transcriber
            .transcribe_segments(
                vec![
                    test_segment(10, 0, 16_000, 11),
                    test_segment(11, 1000, 16_000, 12),
                    test_segment(12, 2000, 16_000, 13),
                    test_segment(13, 3000, 16_000, 14),
                ],
                &TranscribePolicy::default(),
                None,
            )
            .await
            .unwrap();
        let state = state.lock().unwrap();
        let later = &state.batches[start..];
        assert!(!later.is_empty());
        assert!(
            later.iter().all(|batch| batch.markers.len() <= 2),
            "future batches should use reduced limit: {:?}",
            later.iter().map(|batch| &batch.markers).collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn chunked_batching_isolates_failures_and_skips_saved_segments_on_retry() {
        let stages = MemoryStageStore::default();
        let (mut probe, first_state) = BatchProbe::new();
        probe.fail_markers.push(2);
        let first = ChunkedTranscriber::with_batching(
            Box::new(probe),
            1000,
            BatchConfig {
                batch_size: 3,
                batch_wait_ms: 50,
                max_parallel_segments: 3,
                ..BatchConfig::default()
            },
        );
        let segments = vec![
            test_segment(0, 0, 16_000, 1),
            test_segment(1, 1000, 16_000, 2),
            test_segment(2, 2000, 16_000, 3),
        ];
        let error = first
            .transcribe_segments(
                segments.clone(),
                &TranscribePolicy::default(),
                Some(&stages),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("segment 2 failed"));
        assert_eq!(
            first_state.lock().unwrap().calls.get(&2),
            Some(&1),
            "each segment attempted once"
        );
        assert_eq!(stages.len(), 2, "peer segment results were saved");

        let (retry_probe, retry_state) = BatchProbe::new();
        let retry = ChunkedTranscriber::with_batching(
            Box::new(retry_probe),
            1000,
            BatchConfig {
                batch_size: 3,
                batch_wait_ms: 50,
                max_parallel_segments: 3,
                ..BatchConfig::default()
            },
        );
        let transcript = retry
            .transcribe_segments(segments, &TranscribePolicy::default(), Some(&stages))
            .await
            .unwrap();
        assert_eq!(
            retry_state.lock().unwrap().calls.get(&2),
            Some(&1),
            "saved peer segments were skipped"
        );
        assert_eq!(retry_state.lock().unwrap().calls.get(&1), None);
        assert_eq!(retry_state.lock().unwrap().calls.get(&3), None);
        let texts: Vec<&str> = transcript
            .utterances
            .iter()
            .map(|utterance| utterance.text.as_str())
            .collect();
        assert_eq!(texts, vec!["seg-1", "seg-2", "seg-3"]);
        assert_eq!(stages.len(), 3);
    }

    #[tokio::test]
    async fn chunked_batching_separates_policy_groups() {
        let (probe, state) = BatchProbe::new();
        let transcriber = std::sync::Arc::new(ChunkedTranscriber::with_batching(
            Box::new(probe),
            1000,
            BatchConfig {
                batch_size: 4,
                batch_wait_ms: 100,
                max_parallel_segments: 2,
                ..BatchConfig::default()
            },
        ));
        let policy_en = TranscribePolicy {
            language: Some("en".into()),
            keyterms: Some(vec![sap_domain::KeytermEntry::Plain("alpha".into())]),
            ..TranscribePolicy::default()
        };
        let policy_de = TranscribePolicy {
            language: Some("de".into()),
            keyterms: Some(vec![sap_domain::KeytermEntry::Plain("beta".into())]),
            ..TranscribePolicy::default()
        };
        let en_segments = vec![
            test_segment(0, 0, 16_000, 1),
            test_segment(1, 1000, 16_000, 2),
        ];
        let de_segments = vec![
            test_segment(0, 0, 16_000, 11),
            test_segment(1, 1000, 16_000, 12),
        ];
        let (en_result, de_result) = tokio::join!(
            async {
                transcriber
                    .transcribe_segments(en_segments, &policy_en, None)
                    .await
            },
            async {
                transcriber
                    .transcribe_segments(de_segments, &policy_de, None)
                    .await
            }
        );
        assert_eq!(en_result.unwrap().utterances.len(), 2);
        assert_eq!(de_result.unwrap().utterances.len(), 2);
        let state = state.lock().unwrap();
        assert!(!state.batches.is_empty());
        for batch in &state.batches {
            let first_language = &batch.languages[0];
            assert!(
                batch
                    .languages
                    .iter()
                    .all(|language| language == first_language),
                "policy language mixed across batch: {:?}",
                batch.languages
            );
            let first_terms = &batch.keyterms[0];
            assert!(
                batch.keyterms.iter().all(|terms| terms == first_terms),
                "policy keyterms mixed across batch: {:?}",
                batch.keyterms
            );
        }
    }

    #[tokio::test]
    async fn chunked_batching_mixes_recordings_and_keeps_long_recording_fair() {
        let (probe, state) = BatchProbe::new();
        let transcriber = std::sync::Arc::new(ChunkedTranscriber::with_batching(
            Box::new(probe),
            1000,
            BatchConfig {
                batch_size: 2,
                batch_wait_ms: 100,
                max_parallel_segments: 4,
                ..BatchConfig::default()
            },
        ));
        let long_segments: Vec<AsrSegment> = (0..4)
            .map(|index| test_segment(index, index as u64 * 1000, 16_000, index as i16 + 1))
            .collect();
        let short_segments = vec![
            test_segment(0, 0, 16_000, 101),
            test_segment(1, 1000, 16_000, 102),
        ];
        let policy = TranscribePolicy::default();
        let (long, short) = tokio::join!(
            async {
                transcriber
                    .transcribe_segments(long_segments, &policy, None)
                    .await
            },
            async {
                transcriber
                    .transcribe_segments(short_segments, &policy, None)
                    .await
            }
        );
        let long = long.unwrap();
        let short = short.unwrap();
        let long_texts: Vec<&str> = long
            .utterances
            .iter()
            .map(|utterance| utterance.text.as_str())
            .collect();
        assert_eq!(long_texts, vec!["seg-1", "seg-2", "seg-3", "seg-4"]);
        let short_texts: Vec<&str> = short
            .utterances
            .iter()
            .map(|utterance| utterance.text.as_str())
            .collect();
        assert_eq!(short_texts, vec!["seg-101", "seg-102"]);
        let state = state.lock().unwrap();
        assert!(state.batches.len() >= 3);
        let first = &state.batches[0].markers;
        assert!(
            first.iter().any(|marker| *marker < 100) && first.iter().any(|marker| *marker >= 100),
            "first batch should mix both recordings: {first:?}"
        );
        let second = &state.batches[1].markers;
        assert!(
            second.iter().any(|marker| *marker >= 100),
            "short recording should not wait behind the long one: {second:?}"
        );
    }

    struct BatchOnlyStub {
        fail_marker: Option<i16>,
        batch_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl Transcriber for BatchOnlyStub {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            Err(TranscribeError::new("batch method must be used"))
        }

        async fn transcribe_batch(
            &self,
            clips: &[AudioInput<'_>],
            _policy: &TranscribePolicy,
        ) -> Vec<Result<Transcript, TranscribeError>> {
            self.batch_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            clips
                .iter()
                .map(|clip| {
                    let (marker, _) = wav_marker_and_samples(clip.bytes);
                    if self.fail_marker == Some(marker) {
                        return Err(TranscribeError::new("batch clip failed"));
                    }
                    let token = format!("seg{marker}");
                    Ok(Transcript {
                        language_evidence: None,
                        status: TranscriptStatus::Final,
                        language: Some("en".into()),
                        utterances: vec![Utterance {
                            id: uuid::Uuid::new_v4(),
                            start_ms: 0,
                            end_ms: 500,
                            text: token.clone(),
                            speaker: None,
                            words: vec![Word {
                                id: uuid::Uuid::new_v4(),
                                start_ms: 0,
                                end_ms: 500,
                                text: token,
                                confidence: Some(0.9),
                                estimated: false,
                            }],
                            agreement_score: None,
                            confidence_score: None,
                            flagged_for_review: false,
                            flag_reasons: Vec::new(),
                            contested_spans: Vec::new(),
                            keyterms: Vec::new(),
                            echo: None,
                            language: Some("en".into()),
                            language_confidence: None,
                            language_source: None,
                        }],
                        model_provenance: Vec::new(),
                        skipped_speaker_ids: Vec::new(),
                        warnings: Vec::new(),
                        skipped_audio_ms: 0,
                        speech_disagreements: Vec::new(),
                        second_check_model_ms: None,
                        invented_text_removed: Default::default(),
                        languages: Vec::new(),
                    })
                })
                .collect()
        }
    }

    struct NamedBatchStub {
        name: &'static str,
        languages: Option<&'static [&'static str]>,
        short: bool,
    }

    #[async_trait]
    impl Transcriber for NamedBatchStub {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            Err(TranscribeError::new("batch method must be used"))
        }

        async fn transcribe_batch(
            &self,
            clips: &[AudioInput<'_>],
            policy: &TranscribePolicy,
        ) -> Vec<Result<Transcript, TranscribeError>> {
            let mut results: Vec<Result<Transcript, TranscribeError>> = clips
                .iter()
                .map(|clip| {
                    let (marker, _) = wav_marker_and_samples(clip.bytes);
                    let token = format!("seg{marker}");
                    Ok(Transcript {
                        language_evidence: None,
                        status: TranscriptStatus::Final,
                        language: policy.language.clone(),
                        utterances: vec![Utterance {
                            id: uuid::Uuid::new_v4(),
                            start_ms: 0,
                            end_ms: 500,
                            text: token.clone(),
                            speaker: None,
                            words: vec![Word {
                                id: uuid::Uuid::new_v4(),
                                start_ms: 0,
                                end_ms: 500,
                                text: token,
                                confidence: Some(0.9),
                                estimated: false,
                            }],
                            agreement_score: None,
                            confidence_score: None,
                            flagged_for_review: false,
                            flag_reasons: Vec::new(),
                            contested_spans: Vec::new(),
                            keyterms: Vec::new(),
                            echo: None,
                            language: policy.language.clone(),
                            language_confidence: None,
                            language_source: None,
                        }],
                        model_provenance: Vec::new(),
                        skipped_speaker_ids: Vec::new(),
                        warnings: Vec::new(),
                        skipped_audio_ms: 0,
                        speech_disagreements: Vec::new(),
                        second_check_model_ms: None,
                        invented_text_removed: Default::default(),
                        languages: Vec::new(),
                    })
                })
                .collect();
            if self.short {
                results.truncate(1);
            }
            results
        }

        fn models(&self) -> Vec<ModelInfo> {
            vec![ModelInfo::new(self.name, "1")]
        }

        fn supported_languages(&self) -> Option<&'static [&'static str]> {
            self.languages
        }
    }

    #[tokio::test]
    async fn multi_model_batch_preserves_skipped_language_provenance() {
        const ZH_ONLY: &[&str] = &["zh"];
        const EN_ONLY: &[&str] = &["en"];
        let transcriber = MultiModelTranscriber::new(vec![
            (
                Box::new(NamedBatchStub {
                    name: "zh-model",
                    languages: Some(ZH_ONLY),
                    short: false,
                }),
                1.0,
            ),
            (
                Box::new(NamedBatchStub {
                    name: "en-model",
                    languages: Some(EN_ONLY),
                    short: false,
                }),
                1.0,
            ),
        ]);
        let wav = pcm16k_to_wav(&vec![5_i16; 160]).unwrap();
        let clips = [AudioInput {
            bytes: &wav,
            media_type: "audio/wav",
        }];
        let policy = TranscribePolicy {
            language: Some("zh".into()),
            ..TranscribePolicy::default()
        };
        let results = transcriber.transcribe_batch(&clips, &policy).await;
        let transcript = results[0].as_ref().unwrap();
        let skipped = transcript
            .model_provenance
            .iter()
            .find(|entry| entry.model == "en-model")
            .expect("unsupported model provenance must remain on batched clips");
        assert_eq!(skipped.status, ModelStatus::Skipped);
        assert!(
            skipped
                .error
                .as_deref()
                .is_some_and(|error| error.contains("does not support language zh")),
            "{:?}",
            skipped.error
        );
    }

    #[tokio::test]
    async fn multi_model_batch_assigns_short_model_output_to_the_right_clip() {
        const EN_ONLY: &[&str] = &["en"];
        let transcriber = MultiModelTranscriber::new(vec![
            (
                Box::new(NamedBatchStub {
                    name: "short-model",
                    languages: Some(EN_ONLY),
                    short: true,
                }),
                1.0,
            ),
            (
                Box::new(NamedBatchStub {
                    name: "full-model",
                    languages: Some(EN_ONLY),
                    short: false,
                }),
                1.0,
            ),
        ]);
        let first = pcm16k_to_wav(&vec![1_i16; 160]).unwrap();
        let second = pcm16k_to_wav(&vec![2_i16; 160]).unwrap();
        let clips = [
            AudioInput {
                bytes: &first,
                media_type: "audio/wav",
            },
            AudioInput {
                bytes: &second,
                media_type: "audio/wav",
            },
        ];
        let results = transcriber
            .transcribe_batch(&clips, &TranscribePolicy::default())
            .await;
        assert_eq!(results[0].as_ref().unwrap().utterances[0].text, "seg1");
        let second_result = results[1].as_ref().unwrap();
        assert_eq!(
            second_result.utterances[0].text, "seg2",
            "short model output must not shift the other model's later clip result"
        );
        let short = second_result
            .model_provenance
            .iter()
            .find(|entry| entry.model == "short-model")
            .expect("missing short-model failure provenance");
        assert_eq!(short.status, ModelStatus::Failed);
        assert!(
            second_result
                .model_provenance
                .iter()
                .any(|entry| entry.model == "full-model" && entry.status == ModelStatus::Succeeded)
        );
    }

    #[tokio::test]
    async fn multi_model_batches_each_model_and_isolates_clip_failures() {
        let first_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let second_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let transcriber = MultiModelTranscriber::new(vec![
            (
                Box::new(BatchOnlyStub {
                    fail_marker: Some(2),
                    batch_calls: first_calls.clone(),
                }),
                1.0,
            ),
            (
                Box::new(BatchOnlyStub {
                    fail_marker: None,
                    batch_calls: second_calls.clone(),
                }),
                1.0,
            ),
        ]);
        let first_wav = pcm16k_to_wav(&vec![1_i16; 160]).unwrap();
        let second_wav = pcm16k_to_wav(&vec![2_i16; 160]).unwrap();
        let clips = [
            AudioInput {
                bytes: &first_wav,
                media_type: "audio/wav",
            },
            AudioInput {
                bytes: &second_wav,
                media_type: "audio/wav",
            },
        ];
        let results = transcriber
            .transcribe_batch(&clips, &TranscribePolicy::default())
            .await;
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].as_ref().unwrap().utterances[0].text, "seg1");
        assert_eq!(
            results[1].as_ref().unwrap().utterances[0].text,
            "seg2",
            "one model failing a clip must not fail the other model's result"
        );
        assert_eq!(first_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(second_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    struct ChunkedReader {
        bytes: Vec<u8>,
        offset: usize,
        chunk: usize,
        max_read: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl tokio::io::AsyncRead for ChunkedReader {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let this = self.get_mut();
            let remaining = this.bytes.len().saturating_sub(this.offset);
            let take = remaining.min(this.chunk).min(buf.remaining());
            this.max_read
                .fetch_max(buf.remaining(), std::sync::atomic::Ordering::SeqCst);
            if take > 0 {
                buf.put_slice(&this.bytes[this.offset..this.offset + take]);
                this.offset += take;
            }
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn chunked_transcriber_streams_reader_input_in_bounded_chunks() {
        let (probe, _state) = BatchProbe::new();
        let transcriber = ChunkedTranscriber::with_batching(
            Box::new(probe),
            1000,
            BatchConfig {
                batch_size: 2,
                batch_wait_ms: 20,
                max_parallel_segments: 2,
                ..BatchConfig::default()
            },
        );
        assert!(transcriber.supports_reader());
        let wav = chunked_audio();
        let max_read = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reader = ChunkedReader {
            bytes: wav,
            offset: 0,
            chunk: 4096,
            max_read: max_read.clone(),
        };
        let transcript = transcriber
            .transcribe_reader(
                Box::new(reader),
                "audio/wav",
                &TranscribePolicy::default(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(transcript.utterances.len(), 3);
        assert!(
            max_read.load(std::sync::atomic::Ordering::SeqCst) <= 64 * 1024,
            "reader must be consumed in bounded chunks"
        );
        assert_eq!(transcriber.batch_metrics().clips_total, 4);
    }

    #[tokio::test]
    async fn chunked_batching_matches_sequential_transcript_for_fake_engine() {
        let wav = chunked_audio();
        let (sequential_probe, _) = BatchProbe::new();
        let sequential = ChunkedTranscriber::new(Box::new(sequential_probe), 1000)
            .transcribe(
                AudioInput {
                    bytes: &wav,
                    media_type: "audio/wav",
                },
                &TranscribePolicy::default(),
            )
            .await
            .unwrap();
        let (batched_probe, _) = BatchProbe::new();
        let batched = ChunkedTranscriber::with_batching(
            Box::new(batched_probe),
            1000,
            BatchConfig {
                batch_size: 2,
                batch_wait_ms: 20,
                max_parallel_segments: 2,
                ..BatchConfig::default()
            },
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
        let summarize = |transcript: &Transcript| -> Vec<(String, u64, u64)> {
            transcript
                .utterances
                .iter()
                .map(|utterance| (utterance.text.clone(), utterance.start_ms, utterance.end_ms))
                .collect()
        };
        assert_eq!(summarize(&sequential), summarize(&batched));
        assert_eq!(sequential.language, batched.language);
    }

    struct PanicProbe;

    #[async_trait]
    impl Transcriber for PanicProbe {
        async fn transcribe(
            &self,
            _audio: AudioInput<'_>,
            _policy: &TranscribePolicy,
        ) -> Result<Transcript, TranscribeError> {
            panic!("synthetic model panic");
        }

        async fn transcribe_batch(
            &self,
            _clips: &[AudioInput<'_>],
            _policy: &TranscribePolicy,
        ) -> Vec<Result<Transcript, TranscribeError>> {
            panic!("synthetic batch panic");
        }
    }

    #[tokio::test]
    async fn chunked_batching_separates_same_policy_tenants() {
        let (probe, state) = BatchProbe::new();
        let transcriber = std::sync::Arc::new(ChunkedTranscriber::with_batching(
            Box::new(probe),
            1000,
            BatchConfig {
                batch_size: 4,
                batch_wait_ms: 100,
                max_parallel_segments: 2,
                ..BatchConfig::default()
            },
        ));
        let policy_a = TranscribePolicy {
            language: Some("en".into()),
            batch_isolation_key: Some("tenant-a:app".into()),
            ..TranscribePolicy::default()
        };
        let policy_b = TranscribePolicy {
            language: Some("en".into()),
            batch_isolation_key: Some("tenant-b:app".into()),
            ..TranscribePolicy::default()
        };
        let a_segments = vec![
            test_segment(0, 0, 16_000, 1),
            test_segment(1, 1000, 16_000, 2),
        ];
        let b_segments = vec![
            test_segment(0, 0, 16_000, 11),
            test_segment(1, 1000, 16_000, 12),
        ];
        let (a_result, b_result) = tokio::join!(
            async {
                transcriber
                    .transcribe_segments(a_segments, &policy_a, None)
                    .await
            },
            async {
                transcriber
                    .transcribe_segments(b_segments, &policy_b, None)
                    .await
            }
        );
        assert_eq!(a_result.unwrap().utterances.len(), 2);
        assert_eq!(b_result.unwrap().utterances.len(), 2);
        let state = state.lock().unwrap();
        assert!(
            state
                .batches
                .iter()
                .all(|batch| !(batch.markers.iter().any(|marker| *marker < 10)
                    && batch.markers.iter().any(|marker| *marker >= 10))),
            "same-policy tenants must not share a batch: {:?}",
            state.batches
        );
    }

    #[tokio::test]
    async fn chunked_batching_panics_fail_submissions_instead_of_hanging() {
        let transcriber = ChunkedTranscriber::with_batching(
            Box::new(PanicProbe),
            1000,
            BatchConfig {
                batch_size: 2,
                batch_wait_ms: 20,
                max_parallel_segments: 4,
                ..BatchConfig::default()
            },
        );
        let segments: Vec<AsrSegment> = (0..4)
            .map(|index| test_segment(index, index as u64 * 1000, 16_000, index as i16 + 1))
            .collect();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            transcriber.transcribe_segments(segments, &TranscribePolicy::default(), None),
        )
        .await
        .expect("panicking batch must not hang callers");
        let error = result.unwrap_err();
        assert!(error.to_string().contains("panicked"), "{error}");
    }

    #[tokio::test]
    async fn chunked_batching_oom_recovers_limit_and_resplits_queued_chunks() {
        let (mut probe, state) = BatchProbe::new();
        probe.oom_markers.extend([1, 2, 3, 4]);
        let transcriber = ChunkedTranscriber::with_batching(
            Box::new(probe),
            1000,
            BatchConfig {
                batch_size: 4,
                batch_wait_ms: 50,
                max_parallel_segments: 4,
                ..BatchConfig::default()
            },
        );
        let first = transcriber
            .transcribe_segments(
                vec![
                    test_segment(0, 0, 16_000, 1),
                    test_segment(1, 1000, 16_000, 2),
                    test_segment(2, 2000, 16_000, 3),
                    test_segment(3, 3000, 16_000, 4),
                ],
                &TranscribePolicy::default(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(first.utterances.len(), 4);
        let sizes: Vec<usize> = state
            .lock()
            .unwrap()
            .batches
            .iter()
            .map(|batch| batch.markers.len())
            .collect();
        assert_eq!(
            sizes,
            vec![4, 2, 1, 1, 1, 1],
            "queued chunks must be re-split when OOM lowers the limit"
        );
        assert_eq!(transcriber.batch_metrics().current_batch_limit, 2);

        transcriber
            .transcribe_segments(
                vec![
                    test_segment(10, 0, 16_000, 11),
                    test_segment(11, 1000, 16_000, 12),
                    test_segment(12, 2000, 16_000, 13),
                    test_segment(13, 3000, 16_000, 14),
                ],
                &TranscribePolicy::default(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(transcriber.batch_metrics().current_batch_limit, 3);
        transcriber
            .transcribe_segments(
                vec![
                    test_segment(20, 0, 16_000, 21),
                    test_segment(21, 1000, 16_000, 22),
                    test_segment(22, 2000, 16_000, 23),
                    test_segment(23, 3000, 16_000, 24),
                ],
                &TranscribePolicy::default(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(transcriber.batch_metrics().current_batch_limit, 4);
    }

    #[tokio::test]
    async fn chunked_batching_oom_recovery_waits_for_cooldown() {
        let (mut probe, state) = BatchProbe::new();
        probe.oom_over = Some(2);
        let transcriber = ChunkedTranscriber::with_batching(
            Box::new(probe),
            1000,
            BatchConfig {
                batch_size: 4,
                batch_wait_ms: 50,
                max_parallel_segments: 4,
                ..BatchConfig::default()
            },
        );
        transcriber
            .transcribe_segments(
                vec![
                    test_segment(0, 0, 16_000, 1),
                    test_segment(1, 1000, 16_000, 2),
                    test_segment(2, 2000, 16_000, 3),
                    test_segment(3, 3000, 16_000, 4),
                ],
                &TranscribePolicy::default(),
                None,
            )
            .await
            .unwrap();
        let sizes: Vec<usize> = state
            .lock()
            .unwrap()
            .batches
            .iter()
            .map(|batch| batch.markers.len())
            .collect();
        assert_eq!(sizes, vec![4, 2, 2]);
        assert_eq!(
            transcriber.batch_metrics().current_batch_limit,
            2,
            "limit must stay lowered during cooldown batches"
        );
        transcriber
            .transcribe_segments(
                vec![
                    test_segment(0, 0, 16_000, 11),
                    test_segment(1, 1000, 16_000, 12),
                    test_segment(2, 2000, 16_000, 13),
                    test_segment(3, 3000, 16_000, 14),
                ],
                &TranscribePolicy::default(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(transcriber.batch_metrics().current_batch_limit, 3);
    }

    #[tokio::test]
    async fn streaming_decoder_bounds_compressed_pcm_and_streams_finish() {
        let compressed = include_bytes!("../tests/fixtures/batch_tone.webm");
        let mut reference = StreamingAudioDecoder::new().unwrap();
        let mut expected = Vec::new();
        for chunk in compressed.chunks(1024) {
            reference.push_into(chunk, &mut expected).await.unwrap();
        }
        reference.end_input();
        while let Some(samples) = reference.next_pcm().await.unwrap() {
            expected.extend(samples);
        }
        assert!(expected.len() > 35 * 16_000);

        let mut decoder = StreamingAudioDecoder::new().unwrap();
        let mut offset = 0_usize;
        let mut decoded_samples = 0_usize;
        let mut saw_backpressure = false;
        let max_soft_bound = MAX_STREAMING_DECODER_BUFFERED_SAMPLES + 16_000;
        while offset < compressed.len() {
            let end = (offset + 1024).min(compressed.len());
            let chunk = &compressed[offset..end];
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            match decoder.push(chunk).await {
                Ok(()) => offset = end,
                Err(error) => {
                    assert!(
                        StreamingAudioDecoder::is_buffer_full_error(&error),
                        "unexpected push error: {error}"
                    );
                    saw_backpressure = true;
                    while let Some(samples) = decoder.try_next_pcm().unwrap() {
                        decoded_samples += samples.len();
                    }
                }
            }
            assert!(
                decoder.buffered_pcm_samples() <= max_soft_bound,
                "decoder buffered {} PCM samples",
                decoder.buffered_pcm_samples()
            );
            assert!(decoder.peak_buffered_pcm_samples() <= max_soft_bound);
        }
        assert!(
            saw_backpressure,
            "expected bounded buffer backpressure for compressed 40s fixture"
        );
        decoder.end_input();
        while let Some(samples) = decoder.next_pcm().await.unwrap() {
            decoded_samples += samples.len();
        }
        assert_eq!(
            decoded_samples,
            expected.len(),
            "backpressure must not drop decoded PCM samples"
        );
        assert!(decoder.peak_buffered_pcm_samples() <= max_soft_bound);
    }

    #[tokio::test]
    async fn chunked_batching_bounds_queued_segments_and_reports_metrics() {
        let (probe, _state) = BatchProbe::new();
        let transcriber = ChunkedTranscriber::with_batching(
            Box::new(probe),
            1000,
            BatchConfig {
                batch_size: 2,
                batch_wait_ms: 0,
                max_parallel_segments: 2,
                max_queued_bytes: 10_000,
                ..BatchConfig::default()
            },
        );
        let segments: Vec<AsrSegment> = (0..20)
            .map(|index| test_segment(index, index as u64 * 1000, 1600, index as i16 + 1))
            .collect();
        let transcript = transcriber
            .transcribe_segments(segments, &TranscribePolicy::default(), None)
            .await
            .unwrap();
        assert_eq!(transcript.utterances.len(), 20);
        let metrics = transcriber.batch_metrics();
        assert_eq!(metrics.clips_total, 20);
        assert!(metrics.batches_total >= 10);
        assert!(
            metrics.peak_queued_clips <= 2,
            "peak queued clips {}",
            metrics.peak_queued_clips
        );
        assert!(
            metrics.peak_queued_bytes <= 10_000,
            "peak queued bytes {}",
            metrics.peak_queued_bytes
        );
        assert!(
            transcriber.peak_in_flight_segment_bytes() > 0
                && transcriber.peak_in_flight_segment_bytes() <= 10_000,
            "peak in-flight bytes {}",
            transcriber.peak_in_flight_segment_bytes()
        );
    }
}
