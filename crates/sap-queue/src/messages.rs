use std::collections::HashMap;

use sap_core::types::{ChannelSpeakers, JobId, KeytermEntry, SpeakerCountRange, SpeakerSource};
use sap_core::usage::{UsageAccumulator, UsageContext};
use serde::{Deserialize, Serialize};

/// Serde default for opt-out booleans that default to `true` (mirrors
/// `sap_core::types::default_true`). Old payloads omitting the field parse to
/// `true`, matching the application default for
/// [`SpeakerLabelMessage::replace_labels_in_transcript`].
const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PreprocessMessage {
    pub job_id: JobId,
    pub audio_path: String,
    /// Caller-supplied grouping context (external id + JSON metadata).
    #[serde(default)]
    pub usage_context: UsageContext,
    /// Accumulated usage carried through the pipeline.
    #[serde(default)]
    pub usage: UsageAccumulator,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiarizeMessage {
    pub job_id: JobId,
    pub audio_path: String,
    /// Speaker-count bounds for diarization clustering (`None` = fully auto).
    pub num_speakers: Option<SpeakerCountRange>,
    /// Per-channel diarization targets for multi-channel audio. `None` for
    /// single-channel audio (the pre-existing behavior).
    #[serde(default)]
    pub channels: Option<Vec<DiarizeChannel>>,
    /// Caller-supplied grouping context (external id + JSON metadata).
    #[serde(default)]
    pub usage_context: UsageContext,
    /// Accumulated usage carried through the pipeline.
    #[serde(default)]
    pub usage: UsageAccumulator,
}

/// One channel's diarization target within a [`DiarizeMessage`] (§13.3).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiarizeChannel {
    /// Absolute path to the per-channel mono WAV file on the shared volume.
    pub audio_path: String,
    /// Speaker-count bounds for this channel's diarization (`None` = fully
    /// auto, or inherited from the request's top-level `num_speakers`).
    #[serde(default)]
    pub num_speakers: Option<SpeakerCountRange>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TranscribeMessage {
    pub job_id: JobId,
    pub audio_path: String,
    /// Keyterms to bias recognition toward. Each entry is a plain string or an
    /// alternate-spelling group; the transcribe worker expands entries into the
    /// flat biasing list sent to asr-primary.
    #[serde(default)]
    pub keyterms: Option<Vec<KeytermEntry>>,
    /// Scene-setting context fed to the asr-primary model as a separate prompt
    /// content item. Never sent to secondary/tertiary models.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Caller-supplied grouping context (external id + JSON metadata).
    #[serde(default)]
    pub usage_context: UsageContext,
    /// Accumulated usage carried through the pipeline.
    #[serde(default)]
    pub usage: UsageAccumulator,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AlignMergeMessage {
    pub job_id: JobId,
    /// Caller-supplied grouping context (external id + JSON metadata).
    #[serde(default)]
    pub usage_context: UsageContext,
    /// Accumulated usage carried through the pipeline.
    #[serde(default)]
    pub usage: UsageAccumulator,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EscalateReconcileMessage {
    pub job_id: JobId,
    pub escalation_width: u8,
    pub escalation_threshold: Option<f64>,
    pub qa_flag_threshold: Option<f64>,
    /// Caller-supplied grouping context (external id + JSON metadata).
    #[serde(default)]
    pub usage_context: UsageContext,
    /// Accumulated usage carried through the pipeline.
    #[serde(default)]
    pub usage: UsageAccumulator,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SpeakerLabelMessage {
    pub job_id: JobId,
    pub speaker_source: Option<SpeakerSource>,
    /// Speaker-count bounds (count-only tier). Consumed upstream by
    /// diarization clustering; `Some` with no `speaker_source` selects the
    /// count-only labeling path.
    pub num_speakers: Option<SpeakerCountRange>,
    /// Per-channel speaker configuration (§13.3). Array index equals the
    /// channel number; present values take precedence over the top-level
    /// fields for that channel.
    #[serde(default)]
    pub channel_speakers: Option<Vec<ChannelSpeakers>>,
    /// Top-level speaker-id → output-label overrides (§13.2). The per-channel
    /// map (in `channel_speakers`) takes precedence for covered channels.
    #[serde(default)]
    pub speaker_labels: Option<HashMap<String, String>>,
    /// Rewrite spoken candidate names to their resolved speaker label in the
    /// transcript (§13.2). `true` by default (opt-out): when `true` and the
    /// resolved tier is `in_cluster`, matched speakers' stored candidate names
    /// are replaced in-transcript with their resolved label. `false` leaves
    /// spoken names untouched while labeling still happens.
    #[serde(default = "default_true")]
    pub replace_labels_in_transcript: bool,
    /// Caller-supplied grouping context (external id + JSON metadata).
    #[serde(default)]
    pub usage_context: UsageContext,
    /// Accumulated usage carried through the pipeline.
    #[serde(default)]
    pub usage: UsageAccumulator,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FinalizeMessage {
    pub job_id: JobId,
    pub webhook_url: Option<String>,
    /// Caller-supplied grouping context (external id + JSON metadata).
    #[serde(default)]
    pub usage_context: UsageContext,
    /// Accumulated usage carried through the pipeline.
    #[serde(default)]
    pub usage: UsageAccumulator,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EnrollmentUpdateMessage {
    pub job_id: JobId,
    pub speaker_id: uuid::Uuid,
    pub segment_audio_path: String,
    pub confidence: f64,
    /// Caller-supplied grouping context (external id + JSON metadata).
    #[serde(default)]
    pub usage_context: UsageContext,
    /// Accumulated usage carried through the pipeline.
    #[serde(default)]
    pub usage: UsageAccumulator,
}

/// Per-cluster speaker match metadata written to the job hash by the
/// speaker-label worker and consumed by the finalize worker to fire
/// `q:enrollment-update` messages.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SpeakerMatchRecord {
    pub cluster_id: String,
    pub label: Option<String>,
    pub confidence: Option<f64>,
    /// Enrolled-speaker id (in-cluster tier only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker_id: Option<uuid::Uuid>,
    /// Path to the sliced segment audio (in-cluster tier only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_audio_path: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preprocess_message_roundtrip() {
        let msg = PreprocessMessage {
            job_id: JobId::new(),
            audio_path: "/tmp/test.wav".into(),
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: PreprocessMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn diarize_message_roundtrip() {
        let msg = DiarizeMessage {
            job_id: JobId::new(),
            audio_path: "/tmp/test.wav".into(),
            num_speakers: Some(SpeakerCountRange {
                min: Some(2),
                max: Some(2),
            }),
            channels: None,
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: DiarizeMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn diarize_message_no_num_speakers() {
        let msg = DiarizeMessage {
            job_id: JobId::new(),
            audio_path: "/tmp/test.wav".into(),
            num_speakers: None,
            channels: None,
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: DiarizeMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn diarize_message_with_channels_roundtrip() {
        let msg = DiarizeMessage {
            job_id: JobId::new(),
            audio_path: "/tmp/original.wav".into(),
            num_speakers: None,
            channels: Some(vec![
                DiarizeChannel {
                    audio_path: "/tmp/ch_0.wav".into(),
                    num_speakers: Some(SpeakerCountRange {
                        min: Some(1),
                        max: Some(1),
                    }),
                },
                DiarizeChannel {
                    audio_path: "/tmp/ch_1.wav".into(),
                    num_speakers: None,
                },
            ]),
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: DiarizeMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn diarize_message_missing_channels_defaults_to_none() {
        let json = serde_json::json!({
            "job_id": JobId::new(),
            "audio_path": "/tmp/test.wav",
        });
        let back: DiarizeMessage = serde_json::from_value(json).unwrap();
        assert_eq!(back.channels, None);
        assert_eq!(back.num_speakers, None);
    }

    #[test]
    fn transcribe_message_roundtrip() {
        let msg = TranscribeMessage {
            job_id: JobId::new(),
            audio_path: "/tmp/test.wav".into(),
            keyterms: Some(vec![
                KeytermEntry::Plain("meeting".into()),
                KeytermEntry::Plain("decision".into()),
            ]),
            prompt: Some("A project planning session.".into()),
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: TranscribeMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn transcribe_message_roundtrip_grouped_keyterms_no_prompt() {
        let msg = TranscribeMessage {
            job_id: JobId::new(),
            audio_path: "/tmp/test.wav".into(),
            keyterms: Some(vec![
                KeytermEntry::Group {
                    keys: vec!["CBT".into(), "see BT".into()],
                },
                KeytermEntry::Plain("AGI".into()),
            ]),
            prompt: None,
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: TranscribeMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);

        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            value["keyterms"][0],
            serde_json::json!({ "keys": ["CBT", "see BT"] })
        );
        assert_eq!(value["keyterms"][1], serde_json::json!("AGI"));
        assert_eq!(value["prompt"], serde_json::Value::Null);
    }

    #[test]
    fn transcribe_message_defaults_absent_fields_to_none() {
        let json = serde_json::json!({
            "job_id": JobId::new(),
            "audio_path": "/tmp/test.wav",
        });
        let back: TranscribeMessage = serde_json::from_value(json).unwrap();
        assert_eq!(back.keyterms, None);
        assert_eq!(back.prompt, None);
    }

    #[test]
    fn align_merge_message_roundtrip() {
        let msg = AlignMergeMessage {
            job_id: JobId::new(),
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: AlignMergeMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn escalate_reconcile_message_roundtrip() {
        let msg = EscalateReconcileMessage {
            job_id: JobId::new(),
            escalation_width: 3,
            escalation_threshold: Some(0.8),
            qa_flag_threshold: Some(0.95),
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: EscalateReconcileMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn speaker_source_roundtrip() {
        let enrollments = SpeakerSource::InCluster {
            ids: Some(vec!["spk-1".into()]),
            enrollment_confidence_floor: None,
            enrollment_sample_cap: None,
        };
        let json = serde_json::to_string(&enrollments).unwrap();
        let back: SpeakerSource = serde_json::from_str(&json).unwrap();
        assert_eq!(enrollments, back);

        let external = SpeakerSource::ExternalApi {
            user_ids: Some(vec!["u1".into()]),
            api_base_url: Some("https://api.example.com".into()),
        };
        let json = serde_json::to_string(&external).unwrap();
        let back: SpeakerSource = serde_json::from_str(&json).unwrap();
        assert_eq!(external, back);
    }

    #[test]
    fn speaker_label_message_roundtrip() {
        let msg = SpeakerLabelMessage {
            job_id: JobId::new(),
            speaker_source: Some(SpeakerSource::ExternalApi {
                user_ids: Some(vec!["u1".into()]),
                api_base_url: Some("https://api.example.com".into()),
            }),
            num_speakers: None,
            channel_speakers: None,
            speaker_labels: None,
            replace_labels_in_transcript: true,
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: SpeakerLabelMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn speaker_label_message_count_only() {
        let msg = SpeakerLabelMessage {
            job_id: JobId::new(),
            speaker_source: None,
            num_speakers: Some(SpeakerCountRange {
                min: Some(3),
                max: Some(3),
            }),
            channel_speakers: None,
            speaker_labels: None,
            replace_labels_in_transcript: false,
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: SpeakerLabelMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn speaker_label_message_with_channel_speakers_roundtrip() {
        let msg = SpeakerLabelMessage {
            job_id: JobId::new(),
            speaker_source: Some(SpeakerSource::InCluster {
                ids: Some(vec!["spk-1".into()]),
                enrollment_confidence_floor: None,
                enrollment_sample_cap: None,
            }),
            num_speakers: None,
            channel_speakers: Some(vec![
                ChannelSpeakers {
                    speaker_source: None,
                    num_speakers: Some(SpeakerCountRange {
                        min: None,
                        max: Some(2),
                    }),
                    speaker_labels: Some(HashMap::from([(
                        "ch0_spk_00".to_string(),
                        "Clinician".to_string(),
                    )])),
                },
                ChannelSpeakers {
                    speaker_source: Some(SpeakerSource::InCluster {
                        ids: Some(vec!["spk-2".into()]),
                        enrollment_confidence_floor: None,
                        enrollment_sample_cap: None,
                    }),
                    num_speakers: None,
                    speaker_labels: None,
                },
            ]),
            speaker_labels: Some(HashMap::from([(
                "spk_0".to_string(),
                "Default".to_string(),
            )])),
            replace_labels_in_transcript: true,
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: SpeakerLabelMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn speaker_label_message_missing_new_fields_defaults_to_none() {
        let json = serde_json::json!({
            "job_id": JobId::new(),
            "speaker_source": null,
            "num_speakers": null,
        });
        let back: SpeakerLabelMessage = serde_json::from_value(json).unwrap();
        assert_eq!(back.channel_speakers, None);
        assert_eq!(back.speaker_labels, None);
        assert!(
            back.replace_labels_in_transcript,
            "missing replace_labels_in_transcript defaults to true"
        );
    }

    #[test]
    fn finalize_message_roundtrip() {
        let msg = FinalizeMessage {
            job_id: JobId::new(),
            webhook_url: Some("https://hooks.example.com/callback".into()),
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: FinalizeMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn finalize_message_no_webhook() {
        let msg = FinalizeMessage {
            job_id: JobId::new(),
            webhook_url: None,
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: FinalizeMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn enrollment_update_message_roundtrip() {
        let msg = EnrollmentUpdateMessage {
            job_id: JobId::new(),
            speaker_id: uuid::Uuid::new_v4(),
            segment_audio_path: "/tmp/segment.wav".into(),
            confidence: 0.92,
            usage_context: UsageContext::default(),
            usage: UsageAccumulator::default(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: EnrollmentUpdateMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn preprocess_message_usage_context_and_usage_roundtrip() {
        let msg = PreprocessMessage {
            job_id: JobId::new(),
            audio_path: "/tmp/test.wav".into(),
            usage_context: UsageContext {
                external_id: Some("cust-42".into()),
                metadata: Some(serde_json::json!({ "tier": "pro", "region": "us-east" })),
            },
            usage: UsageAccumulator {
                input_tokens: 123,
                output_tokens: 456,
                ..UsageAccumulator::default()
            },
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: PreprocessMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn preprocess_message_missing_usage_fields_default() {
        let json = serde_json::json!({
            "job_id": JobId::new(),
            "audio_path": "/tmp/test.wav",
        });
        let back: PreprocessMessage = serde_json::from_value(json).unwrap();
        assert_eq!(back.usage_context, UsageContext::default());
        assert_eq!(back.usage, UsageAccumulator::default());
    }
}
