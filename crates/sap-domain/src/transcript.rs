//! Canonical transcript values shared by live, asynchronous, and agent processing.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::KeytermMatch;

/// Whether a transcript is still a live estimate or an authoritative result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptStatus {
    /// Produced from partial context and subject to replacement.
    Provisional,
    /// Produced by the final processing pass.
    Final,
    /// Was provisional and has been replaced by a newer result.
    Superseded,
}

impl TranscriptStatus {
    /// Returns the value stored in Postgres.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Provisional => "provisional",
            Self::Final => "final",
            Self::Superseded => "superseded",
        }
    }
}

/// A recognized word with its time range.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = TranscriptWord)]
pub struct Word {
    /// Stable identifier used to reference this word in corrections.
    #[serde(default)]
    pub id: Uuid,
    /// Start offset in milliseconds from the start of the audio object.
    pub start_ms: u64,
    /// End offset in milliseconds.
    pub end_ms: u64,
    /// Recognized text, including leading whitespace when supplied by the model.
    pub text: String,
    /// Optional model confidence.
    #[schema(required = true)]
    pub confidence: Option<f32>,
    /// Whether the time range was estimated rather than reported by the model.
    #[serde(default)]
    pub estimated: bool,
}

/// How a speaker is identified in a transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = TranscriptSpeaker)]
pub struct Speaker {
    /// Cluster or identity label, stable within this transcript.
    pub id: String,
    /// Optional caller-owned external identity resolved from snippets.
    #[schema(required = true)]
    pub external_id: Option<String>,
    /// Optional display name resolved from a known speaker.
    #[schema(required = true)]
    pub name: Option<String>,
}

/// A run of words where consensus models disagreed or one model was uncertain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = TranscriptContestedSpan)]
pub struct ContestedSpan {
    /// First word index in the utterance, inclusive.
    pub start_word: usize,
    /// Last word index in the utterance, inclusive.
    pub end_word: usize,
    /// Start offset of the span in milliseconds.
    pub start_ms: u64,
    /// End offset of the span in milliseconds.
    pub end_ms: u64,
    /// Text of the contested words.
    pub text: String,
    /// Mean vote margin (below `0.6` for consensus) or mean word confidence for single-model uncertain words.
    pub margin: f64,
}

/// Evidence explaining why an utterance is considered microphone echo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = TranscriptEchoInfo)]
pub struct EchoInfo {
    /// Human-readable reason shown during review.
    pub reason: String,
    /// Delay from the remote track to the local microphone, in milliseconds.
    pub delay_ms: i64,
    /// Local minus remote loudness over the aligned utterance, in dB.
    pub level_db: f32,
    /// Fraction of local envelope energy unexplained by delayed remote audio.
    pub residual_ratio: f32,
    /// Transcript token similarity to the overlapping remote utterance.
    pub text_similarity: f32,
}

/// Why an utterance was flagged for review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FlagReason {
    /// Multi-model agreement fell below the review threshold.
    LowAgreement,
    /// Mean word confidence fell below the per-model threshold.
    LowWordConfidence,
    /// Language detection confidence was low or missing.
    UncertainLanguage,
    /// The utterance contains repeated words or phrases.
    Repetition,
    /// The amount of text is implausible for the utterance duration.
    ImplausibleTextLength,
    /// Word confidence was unavailable, so certainty could not be verified.
    UnknownWordConfidence,
    /// The model stopped early (for example at the token limit).
    TruncatedOutput,
    /// Speech was kept only by the loudness second check after earshot found none.
    UncertainSpeechDetection,
    /// Model output matched the keyterm prompt echo and was removed.
    PromptEcho,
    /// A trailing subtitle credit appended by the model was removed.
    SubtitleCredit,
}

/// Counts of invented model text removed from a transcript.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub struct InventedTextRemovals {
    /// Prompt-echo segments removed.
    #[serde(default)]
    pub prompt_echo: u64,
    /// Trailing subtitle-credit removals.
    #[serde(default)]
    pub subtitle_credit: u64,
}

impl InventedTextRemovals {
    /// Returns whether no invented text was removed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.prompt_echo == 0 && self.subtitle_credit == 0
    }

    /// Adds another removal count into this total.
    pub fn add(&mut self, other: Self) {
        self.prompt_echo = self.prompt_echo.saturating_add(other.prompt_echo);
        self.subtitle_credit = self.subtitle_credit.saturating_add(other.subtitle_credit);
    }
}

/// How an utterance's language was determined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LanguageSource {
    /// Inferred from the utterance audio or model output.
    Detected,
    /// Copied from a neighbouring utterance because this clip was too short to identify.
    Inherited,
    /// Supplied by the caller in the processing policy.
    Caller,
}

/// One contiguous spoken unit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = TranscriptUtterance)]
pub struct Utterance {
    /// Stable identifier used to revise this unit without replacing the transcript.
    pub id: Uuid,
    /// Start offset in milliseconds.
    pub start_ms: u64,
    /// End offset in milliseconds.
    pub end_ms: u64,
    /// Transcript text for this unit.
    pub text: String,
    /// Speaker assigned to this unit, when known.
    #[schema(required = true)]
    pub speaker: Option<Speaker>,
    /// Words belonging to this unit.
    pub words: Vec<Word>,
    /// Consensus agreement score in `[0.0, 1.0]`, or `None` when unscored.
    #[serde(default)]
    #[schema(required = true)]
    pub agreement_score: Option<f64>,
    /// Single-model confidence score in `[0.0, 1.0]`, or `None` when not scored.
    #[serde(default)]
    #[schema(required = true)]
    pub confidence_score: Option<f64>,
    /// Whether agreement or single-model confidence fell below the review threshold.
    #[serde(default)]
    #[schema(required = true)]
    pub flagged_for_review: bool,
    /// Reasons explaining why this utterance was flagged for review.
    #[serde(default)]
    #[schema(required = true)]
    pub flag_reasons: Vec<FlagReason>,
    /// Contested word runs from consensus or uncertain word runs from one model.
    #[serde(default)]
    #[schema(required = true)]
    pub contested_spans: Vec<ContestedSpan>,
    /// Keyterm matches detected in this unit's text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub keyterms: Vec<KeytermMatch>,
    /// Set when post-processing marked this utterance as remote microphone echo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub echo: Option<EchoInfo>,
    /// Detected, inherited, or caller-given language for this unit.
    #[serde(default)]
    pub language: Option<String>,
    /// Confidence of `language` in `[0.0, 1.0]`, or `None` when unknown.
    #[serde(default)]
    pub language_confidence: Option<f64>,
    /// How `language` was determined.
    #[serde(default)]
    pub language_source: Option<LanguageSource>,
}

/// The processing stage a model contributed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelPurpose {
    /// Automatic speech recognition.
    Asr,
    /// Speaker diarization.
    Diarization,
    /// Speaker embedding.
    Embedding,
    /// Forced word alignment.
    Alignment,
}

/// Outcome of one model for a transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelStatus {
    /// Produced output used in the transcript.
    Succeeded,
    /// Failed and was omitted or degraded consensus.
    Failed,
    /// Was not invoked or contributed no output.
    Skipped,
}

/// Provenance for one model involved in producing a transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ModelProvenance {
    /// Model identifier, such as the service or model family name.
    pub model: String,
    /// Model version or revision.
    pub version: String,
    /// Processing stage the model served.
    pub purpose: ModelPurpose,
    /// Whether the model succeeded, failed, or was skipped.
    pub status: ModelStatus,
    /// Failure or skip reason when the model did not succeed.
    #[schema(required = true)]
    pub error: Option<String>,
    /// Optional model manifest identifier when a model registry is configured.
    #[schema(required = true)]
    pub manifest_id: Option<String>,
}

/// A range where earshot and the loudness second check disagreed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = TranscriptSpeechDisagreement)]
pub struct SpeechDisagreementRange {
    /// Start offset in milliseconds from the start of the audio object.
    pub start_ms: u64,
    /// End offset in milliseconds from the start of the audio object.
    pub end_ms: u64,
}

/// Model evidence from a restricted `expected_languages` run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct LanguageEvidence {
    /// Share of the model's language probability inside the expected list, in `[0, 1]`,
    /// when the model reports one.
    #[schema(required = true)]
    pub allowed_mass: Option<f32>,
    /// Whether the model used a fallback language.
    #[serde(default)]
    #[schema(required = true)]
    pub fallback_used: bool,
    /// Whether the in-list score fell below the review threshold, suggesting an unlisted language.
    #[serde(default)]
    #[schema(required = true)]
    pub low_score: bool,
}

impl LanguageEvidence {
    /// Combines evidence from two windows or hypotheses conservatively.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        let allowed_mass = match (self.allowed_mass, other.allowed_mass) {
            (Some(left), Some(right)) => Some(left.min(right)),
            (Some(mass), None) | (None, Some(mass)) => Some(mass),
            (None, None) => None,
        };
        Self {
            allowed_mass,
            fallback_used: self.fallback_used || other.fallback_used,
            low_score: self.low_score || other.low_score,
        }
    }
}

/// A complete transcript for an audio object or session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Transcript {
    /// Lifecycle of this result.
    #[schema(inline)]
    pub status: TranscriptStatus,
    /// Language spoken for the most time.
    #[schema(required = true)]
    pub language: Option<String>,
    /// Every language found, ordered by spoken time descending.
    #[serde(default)]
    pub languages: Vec<String>,
    /// Model evidence for an `expected_languages` restriction; absent without a list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub language_evidence: Option<LanguageEvidence>,
    /// Ordered spoken units.
    pub utterances: Vec<Utterance>,
    /// Models that produced, failed, or were skipped for this result.
    #[serde(default)]
    #[schema(required = true)]
    pub model_provenance: Vec<ModelProvenance>,
    /// Speaker or user identifiers whose reference snippets were missing or undecodable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub skipped_speaker_ids: Vec<String>,
    /// Non-fatal processing notes, such as models that ignored biasing options.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub warnings: Vec<String>,
    /// Audio time in milliseconds not covered by retained transcription chunks.
    ///
    /// Silent windows and stock-phrase results dropped as invented count as skipped;
    /// audio sent to ASR and retained in the transcript does not.
    #[serde(default)]
    pub skipped_audio_ms: u64,
    /// Ranges where earshot heard nothing but the loudness second check found speech.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub speech_disagreements: Vec<SpeechDisagreementRange>,
    /// Extra model time spent transcribing audio kept only by the second check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub second_check_model_ms: Option<u64>,
    /// Counts of invented model text removed from this transcript.
    #[serde(default, skip_serializing_if = "InventedTextRemovals::is_empty")]
    #[schema(required = false)]
    pub invented_text_removed: InventedTextRemovals,
}

impl Transcript {
    /// Returns a copy with echo-marked utterances omitted unless review is requested.
    #[must_use]
    pub fn view(&self, include_echo: bool) -> Self {
        let mut transcript = self.clone();
        if !include_echo {
            transcript
                .utterances
                .retain(|utterance| utterance.echo.is_none());
        }
        transcript
    }

    /// Sets `language` to the utterance language spoken for the most time and
    /// lists every utterance language in descending spoken duration.
    pub fn update_language_summary(&mut self) {
        let mut totals: Vec<(String, u64)> = Vec::new();
        for utterance in &self.utterances {
            let Some(language) = utterance
                .language
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            else {
                continue;
            };
            let spoken = utterance.end_ms.saturating_sub(utterance.start_ms);
            if let Some((_, total)) = totals.iter_mut().find(|(code, _)| code == language) {
                *total = total.saturating_add(spoken);
            } else {
                totals.push((language.to_owned(), spoken));
            }
        }
        if totals.is_empty() {
            self.languages = self.language.clone().into_iter().collect();
            return;
        }
        let mut ranked = totals.clone();
        ranked.sort_by_key(|entry| std::cmp::Reverse(entry.1));
        self.language = Some(ranked[0].0.clone());
        self.languages = totals.into_iter().map(|(language, _)| language).collect();
        self.languages.sort_by_key(|language| {
            ranked
                .iter()
                .position(|(candidate, _)| candidate == language)
                .unwrap_or(usize::MAX)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_utterances_are_available_only_in_review_view() {
        let kept = Utterance {
            id: Uuid::new_v4(),
            start_ms: 0,
            end_ms: 100,
            text: "real words".into(),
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
            confidence_score: None,
            flag_reasons: Vec::new(),
        };
        let mut marked = kept.clone();
        marked.id = Uuid::new_v4();
        marked.text = "echo words".into();
        marked.echo = Some(EchoInfo {
            reason: "audio and text match remote track".into(),
            delay_ms: 80,
            level_db: -12.0,
            residual_ratio: 0.05,
            text_similarity: 0.95,
        });
        let transcript = Transcript {
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            utterances: vec![kept.clone(), marked.clone()],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            languages: Vec::new(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            invented_text_removed: Default::default(),
        };
        assert_eq!(transcript.view(false).utterances, vec![kept.clone()]);
        let review = transcript.view(true);
        assert_eq!(review.utterances.len(), 2);
        assert_eq!(review.utterances[1].echo.as_ref().unwrap().delay_ms, 80);
        let legacy: Utterance = serde_json::from_str(
            r#"{"id":"00000000-0000-0000-0000-000000000000","start_ms":0,"end_ms":1,"text":"hi","speaker":null,"words":[]}"#,
        )
        .unwrap();
        assert!(legacy.echo.is_none());
    }

    #[test]
    fn legacy_transcript_without_provenance_deserializes() {
        let transcript: Transcript = serde_json::from_value(serde_json::json!({
            "status": "final",
            "language": "en",
            "utterances": []
        }))
        .unwrap();
        assert!(transcript.model_provenance.is_empty());
        assert_eq!(transcript.language_evidence, None);
    }

    #[test]
    fn transcript_without_language_evidence_omits_the_field() {
        let transcript = Transcript {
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
        let value = serde_json::to_value(&transcript).unwrap();
        assert!(value.get("language_evidence").is_none());
    }

    #[test]
    fn language_evidence_merges_worst_score_and_flags() {
        let merged = LanguageEvidence {
            allowed_mass: Some(0.95),
            fallback_used: false,
            low_score: false,
        }
        .merge(LanguageEvidence {
            allowed_mass: Some(0.4),
            fallback_used: true,
            low_score: true,
        });
        assert_eq!(merged.allowed_mass, Some(0.4));
        assert!(merged.fallback_used);
        assert!(merged.low_score);
        let script_only = LanguageEvidence::default().merge(LanguageEvidence {
            allowed_mass: None,
            fallback_used: false,
            low_score: false,
        });
        assert_eq!(script_only.allowed_mass, None);
        assert!(!script_only.low_score);
    }

    #[test]
    fn legacy_transcript_without_utterance_language_fields_deserializes() {
        let transcript: Transcript = serde_json::from_value(serde_json::json!({
            "status": "final",
            "language": "en",
            "utterances": [{
                "id": uuid::Uuid::nil(),
                "start_ms": 0,
                "end_ms": 100,
                "text": "hello",
                "speaker": null,
                "words": []
            }]
        }))
        .unwrap();
        assert_eq!(transcript.language.as_deref(), Some("en"));
        assert!(transcript.languages.is_empty());
        assert_eq!(transcript.utterances[0].language, None);
        assert_eq!(transcript.utterances[0].language_confidence, None);
        assert_eq!(transcript.utterances[0].language_source, None);
    }

    #[test]
    fn legacy_transcript_without_speech_check_fields_deserializes() {
        let transcript = Transcript {
            invented_text_removed: Default::default(),
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            language_evidence: None,
            languages: Vec::new(),
            utterances: Vec::new(),
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
        };
        let value = serde_json::to_value(&transcript).unwrap();
        assert_eq!(value["skipped_audio_ms"], 0);
        assert!(value.get("speech_disagreements").is_none());
        assert!(value.get("second_check_model_ms").is_none());
        let legacy: Transcript = serde_json::from_value(serde_json::json!({
            "status": "final",
            "language": "en",
            "utterances": []
        }))
        .unwrap();
        assert_eq!(legacy.skipped_audio_ms, 0);
        assert!(legacy.speech_disagreements.is_empty());
        assert_eq!(legacy.second_check_model_ms, None);
    }

    #[test]
    fn invented_text_counts_default_empty_and_round_trip() {
        let legacy: Transcript = serde_json::from_value(serde_json::json!({
            "status": "final",
            "language": "en",
            "utterances": []
        }))
        .unwrap();
        assert!(legacy.invented_text_removed.is_empty());
        let mut transcript = legacy;
        transcript.invented_text_removed = InventedTextRemovals {
            prompt_echo: 2,
            subtitle_credit: 1,
        };
        let value = serde_json::to_value(&transcript).unwrap();
        assert_eq!(value["invented_text_removed"]["prompt_echo"], 2);
        assert_eq!(value["invented_text_removed"]["subtitle_credit"], 1);
        assert_eq!(
            serde_json::from_value::<Transcript>(value)
                .unwrap()
                .invented_text_removed,
            InventedTextRemovals {
                prompt_echo: 2,
                subtitle_credit: 1
            }
        );
    }

    #[test]
    fn speech_check_fields_round_trip() {
        let transcript = Transcript {
            invented_text_removed: Default::default(),
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            language_evidence: None,
            languages: Vec::new(),
            utterances: Vec::new(),
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            skipped_audio_ms: 1_250,
            speech_disagreements: vec![SpeechDisagreementRange {
                start_ms: 1_000,
                end_ms: 1_500,
            }],
            second_check_model_ms: Some(42),
        };
        let value = serde_json::to_value(&transcript).unwrap();
        assert_eq!(value["skipped_audio_ms"], 1_250);
        assert_eq!(value["speech_disagreements"][0]["start_ms"], 1_000);
        assert_eq!(value["second_check_model_ms"], 42);
        assert_eq!(
            serde_json::from_value::<Transcript>(value).unwrap(),
            transcript
        );
    }

    #[test]
    fn legacy_transcript_without_review_confidence_fields_deserializes() {
        let transcript: Transcript = serde_json::from_value(serde_json::json!({
            "status": "final",
            "language": "en",
            "utterances": [{
                "id": uuid::Uuid::nil(),
                "start_ms": 0,
                "end_ms": 100,
                "text": "hello",
                "speaker": null,
                "words": []
            }]
        }))
        .unwrap();
        assert_eq!(transcript.utterances[0].confidence_score, None);
        assert!(transcript.utterances[0].flag_reasons.is_empty());
    }

    #[test]
    fn flag_reason_round_trips_as_snake_case() {
        for (reason, expected) in [
            (FlagReason::LowAgreement, "low_agreement"),
            (FlagReason::LowWordConfidence, "low_word_confidence"),
            (FlagReason::UncertainLanguage, "uncertain_language"),
            (FlagReason::Repetition, "repetition"),
            (FlagReason::ImplausibleTextLength, "implausible_text_length"),
            (FlagReason::UnknownWordConfidence, "unknown_word_confidence"),
            (FlagReason::TruncatedOutput, "truncated_output"),
            (
                FlagReason::UncertainSpeechDetection,
                "uncertain_speech_detection",
            ),
            (FlagReason::PromptEcho, "prompt_echo"),
            (FlagReason::SubtitleCredit, "subtitle_credit"),
        ] {
            assert_eq!(serde_json::to_value(reason).unwrap(), expected);
            assert_eq!(
                serde_json::from_value::<FlagReason>(serde_json::json!(expected)).unwrap(),
                reason
            );
        }
    }

    #[test]
    fn model_purpose_round_trips_alignment() {
        assert_eq!(
            serde_json::to_value(ModelPurpose::Alignment).unwrap(),
            "alignment"
        );
        assert_eq!(
            serde_json::from_value::<ModelPurpose>(serde_json::json!("alignment")).unwrap(),
            ModelPurpose::Alignment
        );
    }

    #[test]
    fn language_source_round_trips_as_snake_case() {
        for (source, expected) in [
            (LanguageSource::Detected, "detected"),
            (LanguageSource::Inherited, "inherited"),
            (LanguageSource::Caller, "caller"),
        ] {
            assert_eq!(serde_json::to_value(source).unwrap(), expected);
            assert_eq!(
                serde_json::from_value::<LanguageSource>(serde_json::json!(expected)).unwrap(),
                source
            );
        }
    }

    #[test]
    fn update_language_summary_picks_language_with_most_spoken_time() {
        let utterance = |language: Option<&str>, start_ms: u64, end_ms: u64| Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms,
            end_ms,
            text: String::new(),
            speaker: None,
            words: Vec::new(),
            agreement_score: None,
            confidence_score: None,
            flagged_for_review: false,
            flag_reasons: Vec::new(),
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            language: language.map(str::to_owned),
            language_confidence: language.map(|_| 1.0),
            language_source: language.map(|_| LanguageSource::Detected),
            echo: None,
        };
        let mut transcript = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            language_evidence: None,
            languages: Vec::new(),
            utterances: vec![
                utterance(Some("en"), 0, 1_000),
                utterance(Some("fr"), 1_000, 4_000),
                utterance(Some("en"), 4_000, 4_500),
            ],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
        };
        transcript.update_language_summary();
        assert_eq!(transcript.language.as_deref(), Some("fr"));
        assert_eq!(transcript.languages, vec!["fr".to_owned(), "en".to_owned()]);

        let mut tie = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            status: TranscriptStatus::Final,
            language: Some("fr".into()),
            language_evidence: None,
            languages: Vec::new(),
            utterances: vec![
                utterance(Some("en"), 0, 2_000),
                utterance(Some("fr"), 2_000, 4_000),
            ],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
        };
        tie.update_language_summary();
        assert_eq!(tie.language.as_deref(), Some("en"));
        assert_eq!(tie.languages, vec!["en".to_owned(), "fr".to_owned()]);
    }

    #[test]
    fn model_provenance_round_trips() {
        let transcript = Transcript {
            invented_text_removed: Default::default(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            language_evidence: None,
            status: TranscriptStatus::Provisional,
            language: Some("en".into()),
            languages: Vec::new(),
            utterances: Vec::new(),
            model_provenance: vec![ModelProvenance {
                model: "qwen3-asr".into(),
                version: "1.7b".into(),
                purpose: ModelPurpose::Asr,
                status: ModelStatus::Succeeded,
                error: None,
                manifest_id: Some("qwen3-asr-1.7b".into()),
            }],
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
        };
        let value = serde_json::to_value(&transcript).unwrap();
        assert_eq!(value["model_provenance"][0]["purpose"], "asr");
        assert_eq!(value["model_provenance"][0]["status"], "succeeded");
        assert_eq!(
            value["model_provenance"][0]["manifest_id"],
            "qwen3-asr-1.7b"
        );
        assert_eq!(
            serde_json::from_value::<Transcript>(value).unwrap(),
            transcript
        );
    }
}
