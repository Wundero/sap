//! Per-model, per-kind work capacity advertised and tracked by cluster nodes.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::id::ModelKey;

/// Kind of work competing for model slots.
///
/// These values match the scheduling work classes described in issue #147 so the
/// server can map its scheduling classes directly onto advertised capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkKind {
    /// Live transcription work.
    Live,
    /// Rolling correction work.
    Correction,
    /// Uploaded recording work.
    Recording,
    /// Final pass after a live session.
    LiveFinal,
}

impl WorkKind {
    /// All work kinds in stable order.
    pub const ALL: [Self; 4] = [
        Self::Live,
        Self::Correction,
        Self::Recording,
        Self::LiveFinal,
    ];

    /// Returns the stable lower-case label for this work kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Correction => "correction",
            Self::Recording => "recording",
            Self::LiveFinal => "live_final",
        }
    }
}

/// Free capacity reported by a node for each model and kind of work.
pub type FreeCapacity = BTreeMap<ModelKey, BTreeMap<WorkKind, u32>>;
