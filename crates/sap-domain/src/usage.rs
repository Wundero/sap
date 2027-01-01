//! Metered operation catalog and usage-ledger vocabulary.

use serde::{Deserialize, Serialize};

/// Whether a recorded quantity was measured or estimated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageQuality {
    /// Directly measured by the operation.
    Measured,
    /// Estimated because the measured value is not available yet.
    Estimated,
}

impl UsageQuality {
    /// Stable database and wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Measured => "measured",
            Self::Estimated => "estimated",
        }
    }
}

/// Why a usage record is deployment overhead rather than tenant-billable usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverheadCause {
    /// A failed attempt caused by the deployment.
    FailedAttempt,
    /// Shadow model evaluation.
    ShadowModel,
    /// Re-embedding existing speaker data after a model change.
    Reembedding,
    /// Evaluation or benchmarking work.
    Evaluation,
    /// Email delivery.
    Email,
    /// Shared service or infrastructure work.
    SharedService,
}

impl OverheadCause {
    /// Stable database and wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FailedAttempt => "failed_attempt",
            Self::ShadowModel => "shadow_model",
            Self::Reembedding => "reembedding",
            Self::Evaluation => "evaluation",
            Self::Email => "email",
            Self::SharedService => "shared_service",
        }
    }
}

/// Billing class of a usage record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageBilling {
    /// Tenant-billable usage.
    Billable,
    /// Deployment overhead that is never tenant-billable.
    Overhead(OverheadCause),
}

impl UsageBilling {
    /// Returns whether the record is tenant-billable.
    #[must_use]
    pub const fn billable(self) -> bool {
        matches!(self, Self::Billable)
    }

    /// Returns the overhead cause for overhead records.
    #[must_use]
    pub const fn overhead_cause(self) -> Option<OverheadCause> {
        match self {
            Self::Billable => None,
            Self::Overhead(cause) => Some(cause),
        }
    }
}

/// Whether a record is original usage or an append-only correction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageEntryKind {
    /// Original usage record.
    Usage,
    /// Correction or adjustment appended later.
    Correction,
}

impl UsageEntryKind {
    /// Stable database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Usage => "usage",
            Self::Correction => "correction",
        }
    }
}

/// Canonical usage dimensions. Later slices can add measured resource values
/// under the same dimension names without changing the ledger shape.
pub mod dimensions {
    /// Audio seconds processed or synthesized.
    pub const AUDIO_SECONDS: &str = "audio_seconds";
    /// Text characters synthesized or processed.
    pub const CHARACTERS: &str = "characters";
    /// LLM or provider tokens.
    pub const TOKENS: &str = "tokens";
    /// Uploaded or stored bytes.
    pub const BYTES: &str = "bytes";
    /// Generic operation/request count.
    pub const ITEMS: &str = "items";
    /// Failed work attempts.
    pub const ATTEMPTS: &str = "attempts";
    /// GPU seconds consumed.
    pub const GPU_SECONDS: &str = "gpu_seconds";
    /// GPU memory in GB-seconds.
    pub const GPU_MEMORY_GB_SECONDS: &str = "gpu_memory_gb_seconds";
    /// CPU seconds consumed.
    pub const CPU_SECONDS: &str = "cpu_seconds";
    /// RAM in GB-seconds.
    pub const RAM_GB_SECONDS: &str = "ram_gb_seconds";
    /// Fractional machine occupancy seconds attributed to work.
    pub const MACHINE_SECONDS: &str = "machine_seconds";
    /// Machine uptime capacity seconds.
    pub const UPTIME_SECONDS: &str = "uptime_seconds";
    /// Stored byte-hours.
    pub const BYTE_HOURS: &str = "byte_hours";
    /// Storage object requests.
    pub const OBJECT_REQUESTS: &str = "object_requests";
    /// Network bytes transferred.
    pub const NETWORK_BYTES: &str = "network_bytes";
    /// External provider units not covered by a specific dimension.
    pub const EXTERNAL_UNITS: &str = "external_units";
}

/// All known usage dimensions.
pub const USAGE_DIMENSIONS: &[&str] = &[
    dimensions::AUDIO_SECONDS,
    dimensions::CHARACTERS,
    dimensions::TOKENS,
    dimensions::BYTES,
    dimensions::ITEMS,
    dimensions::ATTEMPTS,
    dimensions::GPU_SECONDS,
    dimensions::GPU_MEMORY_GB_SECONDS,
    dimensions::CPU_SECONDS,
    dimensions::RAM_GB_SECONDS,
    dimensions::MACHINE_SECONDS,
    dimensions::UPTIME_SECONDS,
    dimensions::BYTE_HOURS,
    dimensions::OBJECT_REQUESTS,
    dimensions::NETWORK_BYTES,
    dimensions::EXTERNAL_UNITS,
];

/// Catalog entry for one metered operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeteredOperationSpec {
    /// Stable operation name written to usage records.
    pub operation: &'static str,
    /// Short human description.
    pub description: &'static str,
    /// Dimensions this operation can write.
    pub dimensions: &'static [&'static str],
}

/// Catalog of every metered operation in this slice.
pub const METERED_OPERATIONS: &[MeteredOperationSpec] = &[
    MeteredOperationSpec {
        operation: "transcribe",
        description: "Asynchronous and retried transcription work",
        dimensions: &[
            dimensions::AUDIO_SECONDS,
            dimensions::ATTEMPTS,
            dimensions::GPU_SECONDS,
            dimensions::GPU_MEMORY_GB_SECONDS,
            dimensions::CPU_SECONDS,
            dimensions::RAM_GB_SECONDS,
            dimensions::MACHINE_SECONDS,
        ],
    },
    MeteredOperationSpec {
        operation: "transcribe_live",
        description: "Live preview transcription windows",
        dimensions: &[
            dimensions::AUDIO_SECONDS,
            dimensions::GPU_SECONDS,
            dimensions::GPU_MEMORY_GB_SECONDS,
            dimensions::CPU_SECONDS,
            dimensions::RAM_GB_SECONDS,
            dimensions::MACHINE_SECONDS,
        ],
    },
    MeteredOperationSpec {
        operation: "diarize",
        description: "Speaker diarization",
        dimensions: &[
            dimensions::AUDIO_SECONDS,
            dimensions::ATTEMPTS,
            dimensions::GPU_SECONDS,
            dimensions::GPU_MEMORY_GB_SECONDS,
            dimensions::CPU_SECONDS,
            dimensions::RAM_GB_SECONDS,
            dimensions::MACHINE_SECONDS,
        ],
    },
    MeteredOperationSpec {
        operation: "rolling_correction",
        description: "Rolling correction re-transcription windows",
        dimensions: &[
            dimensions::AUDIO_SECONDS,
            dimensions::ATTEMPTS,
            dimensions::GPU_SECONDS,
            dimensions::GPU_MEMORY_GB_SECONDS,
            dimensions::CPU_SECONDS,
            dimensions::RAM_GB_SECONDS,
            dimensions::MACHINE_SECONDS,
        ],
    },
    MeteredOperationSpec {
        operation: "assemble_session",
        description: "Session audio chunk assembly",
        dimensions: &[dimensions::BYTES, dimensions::ATTEMPTS],
    },
    MeteredOperationSpec {
        operation: "track_echo",
        description: "Two-track echo post-processing",
        dimensions: &[dimensions::AUDIO_SECONDS, dimensions::ATTEMPTS],
    },
    MeteredOperationSpec {
        operation: "speaker_match",
        description: "Speaker candidate resolution and matching",
        dimensions: &[
            dimensions::AUDIO_SECONDS,
            dimensions::ATTEMPTS,
            dimensions::GPU_SECONDS,
            dimensions::GPU_MEMORY_GB_SECONDS,
            dimensions::CPU_SECONDS,
            dimensions::RAM_GB_SECONDS,
            dimensions::MACHINE_SECONDS,
        ],
    },
    MeteredOperationSpec {
        operation: "embed",
        description: "Speaker sample or snippet embedding",
        dimensions: &[
            dimensions::AUDIO_SECONDS,
            dimensions::ATTEMPTS,
            dimensions::GPU_SECONDS,
            dimensions::GPU_MEMORY_GB_SECONDS,
            dimensions::CPU_SECONDS,
            dimensions::RAM_GB_SECONDS,
            dimensions::MACHINE_SECONDS,
        ],
    },
    MeteredOperationSpec {
        operation: "synthesize",
        description: "Speech synthesis from text",
        dimensions: &[
            dimensions::CHARACTERS,
            dimensions::ATTEMPTS,
            dimensions::GPU_SECONDS,
            dimensions::GPU_MEMORY_GB_SECONDS,
            dimensions::CPU_SECONDS,
            dimensions::RAM_GB_SECONDS,
            dimensions::MACHINE_SECONDS,
        ],
    },
    MeteredOperationSpec {
        operation: "chat",
        description: "Conversational LLM request",
        dimensions: &[
            dimensions::TOKENS,
            dimensions::ATTEMPTS,
            dimensions::GPU_SECONDS,
            dimensions::GPU_MEMORY_GB_SECONDS,
            dimensions::CPU_SECONDS,
            dimensions::RAM_GB_SECONDS,
            dimensions::MACHINE_SECONDS,
        ],
    },
    MeteredOperationSpec {
        operation: "upload_audio",
        description: "Complete audio or speaker sample upload",
        dimensions: &[dimensions::BYTES],
    },
    MeteredOperationSpec {
        operation: "upload_chunk",
        description: "Framed recording or session chunk upload",
        dimensions: &[dimensions::BYTES],
    },
    MeteredOperationSpec {
        operation: "reembed",
        description: "Re-embedding retained speaker samples (overhead)",
        dimensions: &[dimensions::AUDIO_SECONDS],
    },
    MeteredOperationSpec {
        operation: "shadow_evaluate",
        description: "Shadow model evaluation (overhead)",
        dimensions: &[
            dimensions::AUDIO_SECONDS,
            dimensions::GPU_SECONDS,
            dimensions::GPU_MEMORY_GB_SECONDS,
            dimensions::CPU_SECONDS,
            dimensions::RAM_GB_SECONDS,
            dimensions::MACHINE_SECONDS,
        ],
    },
    MeteredOperationSpec {
        operation: "evaluate",
        description: "Offline evaluation or benchmarking (overhead)",
        dimensions: &[
            dimensions::AUDIO_SECONDS,
            dimensions::ITEMS,
            dimensions::GPU_SECONDS,
            dimensions::GPU_MEMORY_GB_SECONDS,
            dimensions::CPU_SECONDS,
            dimensions::RAM_GB_SECONDS,
            dimensions::MACHINE_SECONDS,
        ],
    },
    MeteredOperationSpec {
        operation: "email",
        description: "Outbound email delivery (overhead)",
        dimensions: &[dimensions::ITEMS],
    },
    MeteredOperationSpec {
        operation: "storage_audio",
        description: "Stored audio object byte-hours until actual deletion",
        dimensions: &[dimensions::BYTE_HOURS],
    },
    MeteredOperationSpec {
        operation: "storage_multipart",
        description: "Incomplete or abandoned multipart upload byte-hours until cleanup",
        dimensions: &[dimensions::BYTE_HOURS],
    },
    MeteredOperationSpec {
        operation: "storage_object_request",
        description: "Object storage requests counted by write, read, and list",
        dimensions: &[dimensions::OBJECT_REQUESTS],
    },
    MeteredOperationSpec {
        operation: "network_transfer",
        description: "Network bytes transferred by direction and destination class",
        dimensions: &[dimensions::NETWORK_BYTES],
    },
    MeteredOperationSpec {
        operation: "temporary_disk",
        description: "Temporary audio disk byte-hours attributed to a tenant job",
        dimensions: &[dimensions::BYTE_HOURS],
    },
    MeteredOperationSpec {
        operation: "shared_storage",
        description: "Shared database and model cache storage (overhead)",
        dimensions: &[dimensions::BYTE_HOURS],
    },
    MeteredOperationSpec {
        operation: "shared_service",

        description: "Shared deployment service work (overhead)",
        dimensions: &[
            dimensions::ITEMS,
            dimensions::CPU_SECONDS,
            dimensions::RAM_GB_SECONDS,
            dimensions::GPU_SECONDS,
            dimensions::GPU_MEMORY_GB_SECONDS,
            dimensions::MACHINE_SECONDS,
        ],
    },
    MeteredOperationSpec {
        operation: "machine",
        description: "Machine uptime, idle and attributed capacity reconciliation",
        dimensions: &[
            dimensions::UPTIME_SECONDS,
            dimensions::MACHINE_SECONDS,
            dimensions::GPU_SECONDS,
            dimensions::GPU_MEMORY_GB_SECONDS,
            dimensions::CPU_SECONDS,
            dimensions::RAM_GB_SECONDS,
        ],
    },
];

/// Looks up one metered operation catalog entry.
#[must_use]
pub fn metered_operation(operation: &str) -> Option<&'static MeteredOperationSpec> {
    METERED_OPERATIONS
        .iter()
        .find(|spec| spec.operation == operation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn catalog_operations_and_dimensions_are_unique_and_known() {
        let dimensions: BTreeSet<&str> = USAGE_DIMENSIONS.iter().copied().collect();
        assert_eq!(dimensions.len(), USAGE_DIMENSIONS.len());
        let mut operations = BTreeSet::new();
        for spec in METERED_OPERATIONS {
            assert!(!spec.operation.is_empty());
            assert!(operations.insert(spec.operation), "duplicate operation");
            assert!(!spec.dimensions.is_empty());
            for dimension in spec.dimensions {
                assert!(
                    dimensions.contains(dimension),
                    "{} uses unknown dimension {dimension}",
                    spec.operation
                );
            }
            assert!(metered_operation(spec.operation).is_some());
        }
        for cause in [
            OverheadCause::FailedAttempt,
            OverheadCause::ShadowModel,
            OverheadCause::Reembedding,
            OverheadCause::Evaluation,
            OverheadCause::Email,
            OverheadCause::SharedService,
        ] {
            assert!(!cause.as_str().is_empty());
        }
    }
}
