use sap_core::types::{JobId, SpeakerCountRange, SpeakerSource};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreprocessMessage {
    pub job_id: JobId,
    pub audio_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiarizeMessage {
    pub job_id: JobId,
    pub audio_path: String,
    /// Speaker-count bounds for diarization clustering (`None` = fully auto).
    pub num_speakers: Option<SpeakerCountRange>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TranscribeMessage {
    pub job_id: JobId,
    pub audio_path: String,
    pub keyterms: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AlignMergeMessage {
    pub job_id: JobId,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EscalateReconcileMessage {
    pub job_id: JobId,
    pub escalation_width: u8,
    pub escalation_threshold: Option<f64>,
    pub qa_flag_threshold: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SpeakerLabelMessage {
    pub job_id: JobId,
    pub speaker_source: Option<SpeakerSource>,
    /// Speaker-count bounds (count-only tier). Consumed upstream by
    /// diarization clustering; `Some` with no `speaker_source` selects the
    /// count-only labeling path.
    pub num_speakers: Option<SpeakerCountRange>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FinalizeMessage {
    pub job_id: JobId,
    pub webhook_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EnrollmentUpdateMessage {
    pub job_id: JobId,
    pub speaker_id: uuid::Uuid,
    pub segment_audio_path: String,
    pub confidence: f64,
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
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: DiarizeMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn transcribe_message_roundtrip() {
        let msg = TranscribeMessage {
            job_id: JobId::new(),
            audio_path: "/tmp/test.wav".into(),
            keyterms: Some(vec!["meeting".into(), "decision".into()]),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: TranscribeMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn align_merge_message_roundtrip() {
        let msg = AlignMergeMessage {
            job_id: JobId::new(),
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
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: SpeakerLabelMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }

    #[test]
    fn finalize_message_roundtrip() {
        let msg = FinalizeMessage {
            job_id: JobId::new(),
            webhook_url: Some("https://hooks.example.com/callback".into()),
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
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: EnrollmentUpdateMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg, back);
    }
}
