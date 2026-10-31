use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

/// Serde default for fields that opt in to `true` (e.g.
/// `replace_labels_in_transcript`).
const fn default_true() -> bool {
    true
}

/// Premade transcription mode names accepted by the gateway (§12.4).
///
/// A `mode` selects a static bundle of prompt/keyterms/find-replace entries
/// assembled in the finalize worker. Shared by the gateway's parse-time
/// validation and the mode-bundle loader so the two can never drift apart.
pub const PREMADE_MODES: [&str; 2] = ["pharmaceutical", "legal"];

/// Unique identifier for a transcription job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct JobId(pub uuid::Uuid);

impl JobId {
    /// Create a new random JobId.
    #[must_use]
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }
}

impl Default for JobId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<uuid::Uuid> for JobId {
    fn from(id: uuid::Uuid) -> Self {
        Self(id)
    }
}

impl From<JobId> for uuid::Uuid {
    fn from(id: JobId) -> uuid::Uuid {
        id.0
    }
}

/// A speaker cluster identified during diarization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeakerCluster {
    pub cluster_id: String,
    pub label: Option<String>,
    pub confidence: Option<f64>,
}

/// Speaker-labeling source, one of three opt-in full-labeling tiers.
///
/// A request may pick at most one tier. When `speaker_source` is absent the
/// speaker-label worker is a pure passthrough (clusters stay `SPEAKER_00`-style,
/// unlabeled). The `type` field discriminates the variant in JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SpeakerSource {
    /// Match diarization clusters against speakers enrolled in pgvector.
    InCluster {
        /// Speaker ids to pull from the enrollment store.
        #[serde(default)]
        ids: Option<Vec<String>>,
        /// Override the enrollment confidence floor (default `0.95`).
        #[serde(default)]
        enrollment_confidence_floor: Option<f64>,
        /// Override the enrollment sample cap (default `20`).
        #[serde(default)]
        enrollment_sample_cap: Option<u32>,
    },
    /// Fetch raw audio snippets per user id via HTTP, then embed + match.
    ExternalApi {
        /// User ids to fetch snippets for.
        #[serde(default)]
        user_ids: Option<Vec<String>>,
        /// Base URL of the snippet API.
        #[serde(default)]
        api_base_url: Option<String>,
    },
    /// Fetch `bytea` audio snippets from an external Postgres database.
    ExternalPostgres {
        /// User ids to fetch snippets for.
        #[serde(default)]
        user_ids: Option<Vec<String>>,
        /// Connection URL to the external database.
        #[serde(default)]
        postgres_url: Option<String>,
        /// Table name (sanitized against `^[A-Za-z_][A-Za-z0-9_]*$`).
        #[serde(default)]
        table_name: Option<String>,
        /// User-id column name (sanitized).
        #[serde(default)]
        user_id_column: Option<String>,
        /// Audio-snippet column name (sanitized).
        #[serde(default)]
        audio_snippet_column: Option<String>,
    },
}

/// Optional minimum/maximum bound on the number of speakers (§13.1).
///
/// Replaces the V1 plain-integer `num_speakers`. JSON form is
/// `{ "min": int|null, "max": int|null }`: `min: None` means no lower bound,
/// `max: None` means no upper bound (auto-detect). The legacy V1 integer form
/// is intentionally **not** accepted — no alias or untagged tolerance exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerCountRange {
    /// Inclusive lower bound on detected speakers. `None` = no constraint.
    #[serde(default)]
    pub min: Option<u32>,
    /// Inclusive upper bound on detected speakers. `None` = auto-detect.
    #[serde(default)]
    pub max: Option<u32>,
}

/// One entry of the V2 `keyterms` list (§12.2): a plain string or an
/// alternate-spelling group.
///
/// JSON `"CBT"` parses to [`KeytermEntry::Plain`]; JSON
/// `{ "keys": ["CBT", "see BT"] }` parses to [`KeytermEntry::Group`]. Because
/// the encoding is `#[serde(untagged)]` only these two shapes are accepted;
/// any other value is a deserialization error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum KeytermEntry {
    /// A single canonical spelling of the keyterm.
    Plain(String),
    /// Alternate spellings of one keyterm that all bias toward a single
    /// canonical output.
    Group {
        /// Every variant spelling that should be recognized for this keyterm.
        keys: Vec<String>,
    },
}

impl KeytermEntry {
    /// Return the canonical output spelling for this entry.
    ///
    /// [`KeytermEntry::Plain`] yields its own string. [`KeytermEntry::Group`]
    /// yields the **longest** variant (ties keep the last of the longest) as
    /// the canonical form, because the most informative spelling is the best
    /// output label while every variant in [`Self::variants`] remains a
    /// matching input.
    #[must_use]
    pub fn canonical(&self) -> String {
        match self {
            Self::Plain(s) => s.clone(),
            Self::Group { keys } => keys
                .iter()
                .max_by_key(|k| k.len())
                .cloned()
                .unwrap_or_default(),
        }
    }

    /// Return every spelling that should be recognized for this entry.
    ///
    /// [`KeytermEntry::Plain`] yields a single-element list;
    /// [`KeytermEntry::Group`] yields all of its `keys`.
    #[must_use]
    pub fn variants(&self) -> Vec<String> {
        match self {
            Self::Plain(s) => vec![s.clone()],
            Self::Group { keys } => keys.clone(),
        }
    }
}

/// One find/replace directive applied as a post-processing pass (§12.3).
///
/// `key` is the canonical term to detect and `value` its replacement text.
/// When `replace` is `true` a matched span is rewritten to `value`; when
/// `false` the match is only recorded for the §12.5 per-segment `keyterms`
/// annotation and the transcript text is left untouched.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FindReplaceEntry {
    /// Canonical term text to detect.
    pub key: String,
    /// Replacement (or display) text used when `replace` is `true`.
    pub value: String,
    /// Whether matched spans are rewritten (`true`) or annotation-only
    /// (`false`).
    #[serde(default)]
    pub replace: bool,
    /// Alternate spellings of `key` that should also match. `None` = no
    /// alternates, match `key` itself only.
    #[serde(default)]
    pub keys: Option<Vec<String>>,
}

/// A detected keyterm or find/replace match surfaced on a segment (§12.5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeytermMatch {
    /// Canonical keyterm text that was matched.
    pub key: String,
    /// Display/replacement value associated with the match.
    pub value: String,
    /// Start offset of the match within the segment text.
    pub start_index: i32,
    /// End offset of the match within the segment text.
    pub end_index: i32,
    /// Detection confidence (`1.0` for exact literal matches).
    pub confidence: f64,
    /// True when the matched text was rewritten to `value`.
    pub replaced: bool,
}

/// Per-channel speaker configuration for multi-channel audio (§13.3).
///
/// The array index of `TranscriptionRequest::channel_speakers` equals the
/// channel number. The three fields mirror the top-level request speaker
/// knobs; a present value here takes precedence over the top-level
/// configuration for that channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelSpeakers {
    /// Speaker-labeling source for this channel.
    #[serde(default)]
    pub speaker_source: Option<SpeakerSource>,
    /// Speaker-count bounds for this channel.
    #[serde(default)]
    pub num_speakers: Option<SpeakerCountRange>,
    /// Speaker-id → output-label overrides for this channel.
    #[serde(default)]
    pub speaker_labels: Option<HashMap<String, String>>,
}

/// A hypothesis from a single model for a segment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hypothesis {
    pub model: String,
    pub text: String,
    pub confidence: f64,
}

/// Contested span as surfaced to API consumers — includes the actual text for
/// reviewer convenience.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContestedSpan {
    /// Start word index (0-based, relative to the segment's word list).
    #[serde(rename = "start_word")]
    pub start_word: usize,
    /// End word index (inclusive).
    #[serde(rename = "end_word")]
    pub end_word: usize,
    /// The actual text of the contested words, space-joined for display.
    pub text: String,
    /// Mean vote margin across this span (0.0 - 1.0, always < 0.6).
    pub margin: f64,
}

/// A transcribed time segment with speaker and language info.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub speaker: SpeakerCluster,
    pub language: String,
    pub text: String,
    pub confidence: f64,
    /// Signal-to-noise ratio in dB for the segment (diagnostic).
    #[serde(default)]
    pub snr: Option<f64>,
    pub escalated: bool,
    /// True when the secondary model was unavailable during escalation.
    #[serde(default)]
    pub escalation_failed: bool,
    pub agreement_score: Option<f64>,
    pub flagged_for_review: bool,
    pub hypotheses: Option<Vec<Hypothesis>>,
    /// Contested spans detected by 3-way ROVER QA. Present only for 3-way
    /// escalated segments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contested_spans: Option<Vec<ContestedSpan>>,
    /// Zero-based channel this segment came from; `null`/absent for
    /// single-channel audio (§13.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<i32>,
    /// Keyterm / find-replace matches detected in this segment (§12.5).
    /// Absent when there are no matches, or for segments produced by a V1
    /// pipeline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyterms: Option<Vec<KeytermMatch>>,
}

/// The complete transcription result for a job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptResult {
    pub job_id: JobId,
    pub segments: Vec<Segment>,
    pub dominant_language: Option<String>,
    pub duration_seconds: f64,
    pub completed_at: DateTime<Utc>,
}

/// A request to start a new transcription job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptionRequest {
    /// Path to the audio file on the shared volume.
    pub audio_path: String,
    /// Preferred speaker-count bounds (§13.1). JSON `{ "min", "max" }`; the
    /// V1 plain-integer form is intentionally no longer accepted.
    #[serde(default)]
    pub num_speakers: Option<SpeakerCountRange>,
    /// Keyterms to bias recognition toward (§12.2). Each entry is a plain
    /// string or an alternate-spelling group.
    #[serde(default)]
    pub keyterms: Option<Vec<KeytermEntry>>,
    /// Language hint for transcription.
    #[serde(default)]
    pub language: Option<String>,
    /// Webhook URL notified when the job completes.
    pub webhook_url: Option<String>,
    /// Number of surrounding segments to include when escalating.
    #[serde(default)]
    pub escalation_width: Option<u8>,
    /// Agreement-score threshold below which a segment is escalated.
    #[serde(default)]
    pub escalation_threshold: Option<f64>,
    /// Minimum signal-to-noise ratio in dB required for transcription.
    #[serde(default)]
    pub snr_threshold: Option<f64>,
    /// Agreement-score threshold below which a segment is flagged for QA
    /// review. Overrides the conservative default for this request only.
    #[serde(default)]
    pub qa_flag_threshold: Option<f64>,
    /// Optional speaker-labeling source. When absent the speaker-label worker
    /// is a pure passthrough (see [`SpeakerSource`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker_source: Option<SpeakerSource>,
    /// Scene-setting context fed to the asr-primary model (§12.1). When a
    /// premade `mode` is also present this fully replaces the mode's prompt.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Find/replace directives applied as a post-processing pass (§12.3).
    #[serde(default)]
    pub find_replace: Option<Vec<FindReplaceEntry>>,
    /// Premade mode name selecting a static bundle of prompt/keyterms/
    /// find-replace entries (§12.4). Must be one of [`PREMADE_MODES`].
    #[serde(default)]
    pub mode: Option<String>,
    /// Remove filler words ("um", "uh", ...) from the final transcript (§14).
    #[serde(default)]
    pub filter_filler_words: bool,
    /// Speaker-id → output-label overrides (§13.2). Overrides the resolved
    /// label for matching cluster ids.
    #[serde(default)]
    pub speaker_labels: Option<HashMap<String, String>>,
    /// Rewrite spoken candidate names to their resolved speaker label in the
    /// transcript (§13.2). Only meaningful with an `in_cluster` speaker source.
    #[serde(default = "default_true")]
    pub replace_labels_in_transcript: bool,
    /// Per-channel speaker configuration for multi-channel audio (§13.3).
    /// Array index equals the channel number.
    #[serde(default)]
    pub channel_speakers: Option<Vec<ChannelSpeakers>>,
    /// Arbitrary caller-supplied identifier used only for grouping usage records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    /// Arbitrary caller-supplied JSON metadata (flattened into OTel attributes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

/// The lifecycle status of a transcription job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobStatus {
    Pending,
    Preprocessing,
    Diarizing,
    Transcribing,
    Aligning,
    Escalating,
    Labeling,
    Finalizing,
    Completed,
    Failed,
}

impl JobStatus {
    /// Returns true if the job has reached a terminal state.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }

    /// Returns true if the job is still in progress.
    #[must_use]
    pub fn is_active(self) -> bool {
        !self.is_terminal()
    }
}

impl fmt::Display for JobStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Pending => "pending",
            Self::Preprocessing => "preprocessing",
            Self::Diarizing => "diarizing",
            Self::Transcribing => "transcribing",
            Self::Aligning => "aligning",
            Self::Escalating => "escalating",
            Self::Labeling => "labeling",
            Self::Finalizing => "finalizing",
            Self::Completed => "completed",
            Self::Failed => "failed",
        };
        write!(f, "{s}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_roundtrip_full() {
        let segment = Segment {
            start: 1.5,
            end: 5.2,
            speaker: SpeakerCluster {
                cluster_id: "spk_1".into(),
                label: Some("Alice".into()),
                confidence: Some(0.95),
            },
            language: "en".into(),
            text: "Hello world".into(),
            confidence: 0.99,
            snr: Some(12.5),
            escalated: true,
            escalation_failed: true,
            agreement_score: Some(0.85),
            flagged_for_review: true,
            hypotheses: Some(vec![
                Hypothesis {
                    model: "whisper-large".into(),
                    text: "Hello world".into(),
                    confidence: 0.99,
                },
                Hypothesis {
                    model: "sherpa-onnx".into(),
                    text: "Hello world".into(),
                    confidence: 0.97,
                },
            ]),
            contested_spans: Some(vec![ContestedSpan {
                start_word: 0,
                end_word: 1,
                text: "Hello world".into(),
                margin: 0.45,
            }]),
            channel: Some(0),
            keyterms: Some(vec![KeytermMatch {
                key: "CBT".into(),
                value: "cognitive behavioural therapy".into(),
                start_index: 0,
                end_index: 11,
                confidence: 1.0,
                replaced: true,
            }]),
        };
        let json = serde_json::to_string(&segment).expect("serialize segment");
        let back: Segment = serde_json::from_str(&json).expect("deserialize segment");
        assert_eq!(segment, back);
    }

    #[test]
    fn segment_roundtrip_minimal() {
        let segment = Segment {
            start: 0.0,
            end: 3.0,
            speaker: SpeakerCluster {
                cluster_id: "spk_0".into(),
                label: None,
                confidence: None,
            },
            language: "en".into(),
            text: "Hi".into(),
            confidence: 0.98,
            snr: None,
            escalated: false,
            escalation_failed: false,
            agreement_score: None,
            flagged_for_review: false,
            hypotheses: None,
            contested_spans: None,
            channel: None,
            keyterms: None,
        };
        let json = serde_json::to_string(&segment).expect("serialize segment");
        let back: Segment = serde_json::from_str(&json).expect("deserialize segment");
        assert_eq!(segment, back);
    }

    #[test]
    fn transcription_request_full_v2_roundtrip() {
        let req = TranscriptionRequest {
            audio_path: "/tmp/test.wav".into(),
            num_speakers: Some(SpeakerCountRange {
                min: Some(2),
                max: Some(4),
            }),
            keyterms: Some(vec![
                KeytermEntry::Plain("AGI".into()),
                KeytermEntry::Group {
                    keys: vec!["CBT".into(), "see BT".into()],
                },
            ]),
            language: Some("en".into()),
            webhook_url: Some("https://example.com/hook".into()),
            escalation_width: Some(2),
            escalation_threshold: Some(0.15),
            snr_threshold: Some(8.0),
            qa_flag_threshold: Some(0.9),
            speaker_source: Some(SpeakerSource::InCluster {
                ids: Some(vec!["spk-1".into()]),
                enrollment_confidence_floor: None,
                enrollment_sample_cap: None,
            }),
            prompt: Some("A medical review meeting.".into()),
            find_replace: Some(vec![FindReplaceEntry {
                key: "CBT".into(),
                value: "cognitive behavioural therapy".into(),
                replace: true,
                keys: Some(vec!["see BT".into()]),
            }]),
            mode: Some("pharmaceutical".into()),
            filter_filler_words: true,
            speaker_labels: Some(HashMap::from([
                ("spk_0".to_string(), "Clinician".to_string()),
                ("spk_1".to_string(), "Patient".to_string()),
            ])),
            replace_labels_in_transcript: true,
            channel_speakers: Some(vec![ChannelSpeakers {
                speaker_source: None,
                num_speakers: Some(SpeakerCountRange {
                    min: None,
                    max: Some(3),
                }),
                speaker_labels: None,
            }]),
            external_id: None,
            metadata: None,
        };
        let json = serde_json::to_string(&req).expect("serialize request");
        let back: TranscriptionRequest = serde_json::from_str(&json).expect("deserialize request");
        assert_eq!(req, back);

        // Spot-check the wire shape of the reworked fields.
        let value = serde_json::to_value(&req).expect("serialize request value");
        assert_eq!(value["num_speakers"]["min"], serde_json::json!(2));
        assert_eq!(value["num_speakers"]["max"], serde_json::json!(4));
        assert_eq!(value["keyterms"][0], serde_json::json!("AGI"));
        assert_eq!(
            value["keyterms"][1],
            serde_json::json!({ "keys": ["CBT", "see BT"] })
        );
        assert_eq!(value["filter_filler_words"], serde_json::json!(true));
        assert_eq!(
            value["replace_labels_in_transcript"],
            serde_json::json!(true)
        );
        assert_eq!(
            value["speaker_labels"]["spk_0"],
            serde_json::json!("Clinician")
        );
        assert_eq!(
            value["channel_speakers"][0]["num_speakers"],
            serde_json::json!({ "min": null, "max": 3 })
        );
    }

    #[test]
    fn transcription_request_v1_minimal_json_still_parses() {
        // V1-minimal payload: only the required audio_path/webhook_url fields.
        let back: TranscriptionRequest =
            serde_json::from_str(r#"{"audio_path":"x","webhook_url":null}"#)
                .expect("V1-minimal request parses");
        assert_eq!(back.audio_path, "x");
        assert_eq!(back.webhook_url, None);
        assert_eq!(back.num_speakers, None);
        assert_eq!(back.keyterms, None);
        assert_eq!(back.language, None);
        assert_eq!(back.prompt, None);
        assert_eq!(back.mode, None);
        assert!(!back.filter_filler_words);
        assert!(back.replace_labels_in_transcript);
        assert_eq!(back.channel_speakers, None);
        assert_eq!(back.external_id, None);
        assert_eq!(back.metadata, None);
    }

    #[test]
    fn transcription_request_rejects_legacy_integer_num_speakers() {
        // The V1 plain-integer form is deliberately dropped in V2 — no alias
        // or untagged tolerance. Callers must send the `{min,max}` object.
        let result: Result<TranscriptionRequest, _> =
            serde_json::from_str(r#"{"audio_path":"x","webhook_url":null,"num_speakers":3}"#);
        assert!(
            result.is_err(),
            "legacy integer num_speakers must fail to deserialize"
        );
    }

    #[test]
    fn speaker_count_range_roundtrip_bounds() {
        for range in [
            SpeakerCountRange {
                min: Some(2),
                max: None,
            },
            SpeakerCountRange {
                min: None,
                max: Some(3),
            },
            SpeakerCountRange {
                min: Some(1),
                max: Some(5),
            },
            SpeakerCountRange {
                min: None,
                max: None,
            },
        ] {
            let json = serde_json::to_string(&range).expect("serialize range");
            let back: SpeakerCountRange = serde_json::from_str(&json).expect("deserialize range");
            assert_eq!(back, range);
        }
    }

    #[test]
    fn keyterm_entry_group_roundtrip_and_helpers() {
        let plain = KeytermEntry::Plain("CBT".into());
        assert_eq!(plain.canonical(), "CBT");
        assert_eq!(plain.variants(), vec!["CBT".to_string()]);

        let group = KeytermEntry::Group {
            keys: vec!["CBT".into(), "cognitive behavioural therapy".into()],
        };
        let json = serde_json::to_string(&group).expect("serialize group");
        assert_eq!(json, r#"{"keys":["CBT","cognitive behavioural therapy"]}"#);
        let back: KeytermEntry = serde_json::from_str(&json).expect("deserialize group");
        assert_eq!(back, group);

        // Longest variant wins as canonical; all keys stay matching variants.
        assert_eq!(
            group.canonical(),
            "cognitive behavioural therapy".to_string()
        );
        assert_eq!(
            group.variants(),
            vec![
                "CBT".to_string(),
                "cognitive behavioural therapy".to_string()
            ]
        );

        // Plain-string JSON and group JSON both land in the right variants.
        let from_plain: KeytermEntry =
            serde_json::from_str(r#""LLM""#).expect("plain string parses");
        assert_eq!(from_plain, KeytermEntry::Plain("LLM".into()));
    }

    #[test]
    fn keyterm_entry_group_canonical_empty_keys_is_empty_string() {
        let group = KeytermEntry::Group { keys: vec![] };
        assert_eq!(group.canonical(), "");
        assert!(group.variants().is_empty());
    }

    #[test]
    fn find_replace_and_channel_speakers_defaults_apply_on_parse() {
        let entry: FindReplaceEntry =
            serde_json::from_str(r#"{"key":"CBT","value":"cognitive behavioural therapy"}"#)
                .expect("key/value-only entry parses");
        assert!(!entry.replace, "replace defaults to false");
        assert_eq!(entry.keys, None, "keys defaults to None");

        let channel: ChannelSpeakers = serde_json::from_str("{}").expect("empty object parses");
        assert_eq!(channel.speaker_source, None);
        assert_eq!(channel.num_speakers, None);
        assert_eq!(channel.speaker_labels, None);
    }

    #[test]
    fn premade_modes_const_lists_expected_modes() {
        assert_eq!(PREMADE_MODES, ["pharmaceutical", "legal"]);
    }

    #[test]
    fn speaker_source_tagged_enum_roundtrip() {
        let src = SpeakerSource::InCluster {
            ids: Some(vec!["spk-1".into(), "spk-2".into()]),
            enrollment_confidence_floor: Some(0.9),
            enrollment_sample_cap: Some(10),
        };
        let json = serde_json::to_value(&src).expect("serialize in_cluster");
        assert_eq!(json["type"], "in_cluster");
        assert_eq!(json["ids"], serde_json::json!(["spk-1", "spk-2"]));
        let back: SpeakerSource = serde_json::from_value(json).expect("deserialize in_cluster");
        assert_eq!(back, src);
    }

    #[test]
    fn speaker_source_defaults_absent_fields() {
        let json = serde_json::json!({ "type": "external_api", "user_ids": ["u1"] });
        let back: SpeakerSource = serde_json::from_value(json).expect("deserialize external_api");
        assert_eq!(
            back,
            SpeakerSource::ExternalApi {
                user_ids: Some(vec!["u1".into()]),
                api_base_url: None,
            }
        );
    }

    #[test]
    fn speaker_source_external_postgres_roundtrip() {
        let src = SpeakerSource::ExternalPostgres {
            user_ids: Some(vec!["u1".into()]),
            postgres_url: Some("postgres://host/db".into()),
            table_name: Some("users".into()),
            user_id_column: Some("user_id".into()),
            audio_snippet_column: Some("audio_snippet".into()),
        };
        let json = serde_json::to_string(&src).expect("serialize");
        let back: SpeakerSource = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, src);
    }

    #[test]
    fn job_status_display_and_terminal() {
        assert!(JobStatus::Completed.is_terminal());
        assert!(!JobStatus::Pending.is_terminal());
        assert!(!JobStatus::Transcribing.is_terminal());

        assert_eq!(JobStatus::Pending.to_string(), "pending");
        assert_eq!(JobStatus::Diarizing.to_string(), "diarizing");
        assert_eq!(JobStatus::Completed.to_string(), "completed");
    }

    #[test]
    fn job_id_serde() {
        let id = JobId::new();
        let json = serde_json::to_string(&id).expect("serialize JobId");
        let back: JobId = serde_json::from_str(&json).expect("deserialize JobId");
        assert_eq!(uuid::Uuid::from(id), uuid::Uuid::from(back));
    }

    #[test]
    fn segment_serde_omits_null_contested_spans() {
        let segment = Segment {
            start: 0.0,
            end: 1.0,
            speaker: SpeakerCluster {
                cluster_id: "spk_0".into(),
                label: None,
                confidence: None,
            },
            language: "en".into(),
            text: "hi".into(),
            confidence: 0.9,
            snr: None,
            escalated: false,
            escalation_failed: false,
            agreement_score: None,
            flagged_for_review: false,
            hypotheses: None,
            contested_spans: None,
            channel: None,
            keyterms: None,
        };
        let json = serde_json::to_string(&segment).unwrap();
        assert!(!json.contains("contested_spans"));
    }
}
