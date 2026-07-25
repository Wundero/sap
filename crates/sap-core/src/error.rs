use thiserror::Error;

/// Central error type for the SAP audio pipeline.
#[derive(Debug, Error)]
pub enum SapError {
    /// The input audio file is invalid.
    #[error("invalid audio: {0}")]
    InvalidAudio(String),

    /// A pipeline stage failed for a specific reason.
    #[error("stage {stage} failed: {reason}")]
    StageFailed { stage: String, reason: String },

    /// A Redis operation failed.
    #[error("redis error: {0}")]
    RedisError(String),

    /// A model inference returned an error.
    #[error("model error in {model}: {detail}")]
    ModelError { model: String, detail: String },

    /// A webhook delivery failed.
    #[error("webhook error for {url}: {detail}")]
    WebhookError { url: String, detail: String },

    /// The requested speaker was not found.
    #[error("speaker not found: {0}")]
    SpeakerNotFound(String),

    /// JSON serialization or deserialization failed.
    #[error("serialization error: {0}")]
    SerdeError(String),

    /// An I/O error occurred.
    #[error("io error: {0}")]
    IoError(#[from] std::io::Error),

    /// A job with the given ID was not found.
    #[error("job not found: {0}")]
    JobNotFound(uuid::Uuid),

    /// An invalid state transition was attempted.
    #[error("invalid state transition for job {job_id}: from {from} to {to}")]
    InvalidStateTransition {
        job_id: uuid::Uuid,
        from: String,
        to: String,
    },
}

/// Convenience alias for `Result<T, SapError>`.
pub type SapResult<T> = Result<T, SapError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_display() {
        let e = SapError::InvalidAudio("bad format".into());
        assert!(e.to_string().contains("invalid audio"));
        assert!(e.to_string().contains("bad format"));

        let e = SapError::StageFailed {
            stage: "diarizing".into(),
            reason: "no speakers detected".into(),
        };
        assert!(e.to_string().contains("diarizing"));
        assert!(e.to_string().contains("no speakers detected"));

        let e = SapError::RedisError("connection refused".into());
        assert!(e.to_string().contains("redis error"));
        assert!(e.to_string().contains("connection refused"));

        let e = SapError::JobNotFound(uuid::Uuid::nil());
        assert!(e.to_string().contains("job not found"));
        assert!(e.to_string().contains(&uuid::Uuid::nil().to_string()));
    }
}
