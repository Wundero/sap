// Redis Stream key constants for the SAP audio pipeline.

pub const Q_PREPROCESS: &str = "q:preprocess";
pub const Q_DIARIZE: &str = "q:diarize";
pub const Q_TRANSCRIBE_PRIMARY: &str = "q:transcribe-primary";
pub const Q_ALIGN_MERGE: &str = "q:align-merge";
pub const Q_ESCALATE_RECONCILE: &str = "q:escalate-reconcile";
pub const Q_SPEAKER_LABEL: &str = "q:speaker-label";
pub const Q_FINALIZE: &str = "q:finalize";
pub const Q_ENROLLMENT_UPDATE: &str = "q:enrollment-update";
pub const Q_DEAD_LETTER: &str = "q:dead-letter";

/// All processing stage queues in pipeline order.
pub const ALL_STAGE_QUEUES: &[&str] = &[
    Q_PREPROCESS,
    Q_DIARIZE,
    Q_TRANSCRIBE_PRIMARY,
    Q_ALIGN_MERGE,
    Q_ESCALATE_RECONCILE,
    Q_SPEAKER_LABEL,
    Q_FINALIZE,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_values_stable() {
        assert_eq!(Q_PREPROCESS, "q:preprocess");
        assert_eq!(Q_DIARIZE, "q:diarize");
        assert_eq!(Q_TRANSCRIBE_PRIMARY, "q:transcribe-primary");
        assert_eq!(Q_ALIGN_MERGE, "q:align-merge");
        assert_eq!(Q_ESCALATE_RECONCILE, "q:escalate-reconcile");
        assert_eq!(Q_SPEAKER_LABEL, "q:speaker-label");
        assert_eq!(Q_FINALIZE, "q:finalize");
        assert_eq!(Q_ENROLLMENT_UPDATE, "q:enrollment-update");
        assert_eq!(Q_DEAD_LETTER, "q:dead-letter");
    }

    #[test]
    fn all_stage_queues_count() {
        assert_eq!(ALL_STAGE_QUEUES.len(), 7);
    }
}
