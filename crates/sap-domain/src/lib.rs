//! Shared domain types for the speech platform.

mod correction;
pub mod cost;
mod identity;
mod keyterms;
mod network;
mod oauth;
mod recording;
mod session;
mod speakers;
pub mod spend;
mod transcript;
mod usage;

pub use correction::{
    CorrectionEvent, CorrectionKind, CorrectionMode, CorrectionRange, CorrectionSpan,
    DEFAULT_WINDOW_LIFETIME_SECONDS, MAX_TURN_COUNT, MAX_WINDOW_LIFETIME_SECONDS, MIN_TURN_COUNT,
    MIN_WINDOW_LIFETIME_SECONDS, RollingCorrectionConfig,
};
pub use cost::{
    AwsCostConfig, AwsInstanceRate, CostBillingClass, CostCategory, CostError, CostLine, CostUnit,
    CostUsageInput, EstimateRequest, ExpectedCost, MachineContext, MachineProvider,
    MachineRateQuote, OPERATION_ESTIMATORS, OperationCostEstimator, PriceBook, PriceSource,
    PricedCostLine, PricingEngine, PurchaseType, UsageQuantities,
};
pub use identity::{
    ApiKeyId, AppId, OAuthClientId, PrincipalId, ResourceKind, ResourceOwner, TenantId, TenantState,
};
pub use keyterms::{
    FindReplaceEntry, KeytermEntry, KeytermMatch, MAX_FIND_REPLACE_ENTRIES,
    MAX_FIND_REPLACE_KEY_CHARS, MAX_FIND_REPLACE_KEYS, MAX_FIND_REPLACE_TOTAL_CHARS,
    MAX_FIND_REPLACE_VALUE_CHARS, MAX_KEYTERM_CHARS, MAX_KEYTERMS, MAX_KEYTERMS_TOTAL_CHARS,
    MAX_PROMPT_CHARS, PREMADE_MODES, validate_find_replace, validate_keyterms, validate_prompt,
};
pub use network::{NetworkClass, NetworkClassifier, NetworkDirection, ObjectRequestKind};
pub use oauth::{
    AWS_PARTITIONS, AwsRoleArn, OAUTH_ACCESS_TOKEN_TTL_SECONDS, OAuthClientKind,
    OAuthClientRegistrationSource, SUPPORTED_OAUTH_ALGORITHMS, subject_matches,
    validate_aws_role_arn, validate_oauth_algorithm, validate_subject_pattern,
};
pub use recording::{
    MAX_TRACK_RELATIONSHIPS, QUEUE_LIVE_FINAL, QUEUE_RECORDINGS, RecordingId, RecordingPartStatus,
    RecordingSource, RecordingStatus, TrackRef, TrackRelationship, derive_recording_status,
    validate_track_relationships,
};
pub use session::{ConversationState, DraftAnnotation, DraftMode, SessionId, SessionStatus};
pub use speakers::{
    MAX_CANDIDATE_NAME_CHARS, MAX_CANDIDATE_NAMES, MAX_CANDIDATE_NAMES_TOTAL_CHARS,
    MAX_CHANNEL_SPEAKERS, MAX_SPEAKER_ID_BYTES, MAX_SPEAKER_IDS, MAX_SPEAKER_LABEL_CHARS,
    MAX_SPEAKER_LABELS, validate_candidate_names, validate_speaker_ids, validate_speaker_labels,
};
pub use spend::{
    MAX_RESET_PERIOD_LENGTH, ResetPeriodError, ResetSchedule, ResetUnit, advance_period,
    next_period_start, period_containing, utc_midnight,
};
pub use transcript::{
    ContestedSpan, EchoInfo, FlagReason, InventedTextRemovals, LanguageEvidence, LanguageSource,
    ModelProvenance, ModelPurpose, ModelStatus, Speaker, SpeechDisagreementRange, Transcript,
    TranscriptStatus, Utterance, Word,
};
pub use usage::{
    METERED_OPERATIONS, MeteredOperationSpec, OverheadCause, USAGE_DIMENSIONS, UsageBilling,
    UsageEntryKind, UsageQuality, dimensions as usage_dimensions, metered_operation,
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! id_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            /// Creates a new time-ordered identifier.
            #[must_use]
            pub fn new() -> Self {
                Self(Uuid::now_v7())
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

id_type!(
    /// Identifies an immutable audio object.
    AudioObjectId
);
id_type!(
    /// Identifies a durable processing request.
    JobId
);
id_type!(
    /// Identifies one claimable unit of work.
    WorkId
);
id_type!(
    /// Identifies a caller-owned speaker.
    SpeakerId
);
id_type!(
    /// Identifies one speaker audio sample.
    SpeakerSampleId
);
id_type!(
    /// Identifies a stored transcript.
    TranscriptId
);
id_type!(
    /// Identifies a durable conversation.
    ConversationId
);
id_type!(
    /// Identifies one conversation turn.
    TurnId
);

/// The kind of operation a worker can claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkKind {
    /// Produce a transcript for an audio object.
    Transcribe,
    /// Assemble a closed session's chunks into one audio object.
    AssembleSession,
    /// Mark remote-track echo in final transcripts of a declared two-track recording.
    TrackEcho,
}

impl WorkKind {
    /// Returns the value stored in Postgres.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Transcribe => "transcribe",
            Self::AssembleSession => "assemble_session",
            Self::TrackEcho => "track_echo",
        }
    }
}

/// Lifecycle of a durable job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    /// Waiting for work to complete.
    Queued,
    /// At least one work item is executing.
    Running,
    /// All work completed successfully.
    Succeeded,
    /// Work exhausted its attempts.
    Failed,
}

/// Lifecycle of a claimable work item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkStatus {
    /// Available to claim.
    Pending,
    /// Leased by a worker.
    Leased,
    /// Completed successfully.
    Succeeded,
    /// Exhausted attempts.
    Failed,
}

/// Metadata for immutable audio bytes in a configured destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioObject {
    /// Platform identifier.
    pub id: AudioObjectId,
    /// Named destination configured by the sysadmin.
    pub destination: String,
    /// Key within that destination.
    pub object_key: String,
    /// Media type of the raw bytes.
    pub media_type: String,
    /// Size in bytes.
    pub size_bytes: i64,
}

/// A durable processing request and its current lifecycle state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    /// Platform identifier.
    pub id: JobId,
    /// Audio being processed.
    pub audio_id: AudioObjectId,
    /// Caller-selected processing policy.
    pub policy: serde_json::Value,
    /// Current lifecycle state.
    pub status: JobStatus,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_use_time_ordered_uuid_v7() {
        assert_eq!(JobId::new().0.get_version_num(), 7);
        assert_eq!(SessionId::new().0.get_version_num(), 7);
        assert_eq!(RecordingId::new().0.get_version_num(), 7);
    }

    #[test]
    fn utterance_qa_fields_default_for_legacy_json() {
        let utterance: Utterance = serde_json::from_str(
            r#"{"id":"00000000-0000-0000-0000-000000000000","start_ms":0,"end_ms":1,"text":"hi","speaker":null,"words":[]}"#,
        )
        .unwrap();
        assert_eq!(utterance.agreement_score, None);
        assert!(!utterance.flagged_for_review);
        assert!(utterance.contested_spans.is_empty());
    }

    #[test]
    fn word_estimated_flag_defaults_for_legacy_json() {
        let word: Word =
            serde_json::from_str(r#"{"start_ms":0,"end_ms":500,"text":"hello","confidence":0.9}"#)
                .unwrap();
        assert!(!word.estimated);
        let serialized = serde_json::to_value(&word).unwrap();
        assert_eq!(serialized["estimated"], false);
    }
}
