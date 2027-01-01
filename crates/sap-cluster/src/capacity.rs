//! Per-model, per-kind work capacity advertised and tracked by cluster nodes.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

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

/// A receiver had no free slot for a requested model and work kind.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("no free {kind:?} slot for model '{model}'")]
pub struct CapacityRefused {
    /// Model with no free slot.
    pub model: ModelKey,
    /// Work kind that was requested.
    pub kind: WorkKind,
}

#[derive(Debug)]
struct CapacityState {
    totals: FreeCapacity,
    active: BTreeMap<(ModelKey, WorkKind), u32>,
}

/// Tracks used and free slots per model and work kind for one node.
#[derive(Debug)]
pub struct CapacityTracker {
    state: Mutex<CapacityState>,
}

impl CapacityTracker {
    /// Creates a tracker from the total slots available on a node.
    #[must_use]
    pub fn new(totals: FreeCapacity) -> Self {
        Self {
            state: Mutex::new(CapacityState {
                totals,
                active: BTreeMap::new(),
            }),
        }
    }

    /// Returns the currently free slots, shaped for advertisement updates.
    #[must_use]
    pub fn free_slots(&self) -> FreeCapacity {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .totals
            .iter()
            .map(|(model, kinds)| {
                let free = kinds
                    .iter()
                    .map(|(kind, total)| {
                        let active = state
                            .active
                            .get(&(model.clone(), *kind))
                            .copied()
                            .unwrap_or(0);
                        (*kind, total.saturating_sub(active))
                    })
                    .collect();
                (model.clone(), free)
            })
            .collect()
    }

    /// Acquires one slot for every required model and holds it until the lease drops.
    ///
    /// # Errors
    ///
    /// Returns [`CapacityRefused`] when any required model has no free slot.
    pub fn try_acquire(
        self: &Arc<Self>,
        kind: WorkKind,
        required_models: &[ModelKey],
    ) -> Result<CapacityLease, CapacityRefused> {
        let unique_models: Vec<ModelKey> = required_models
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        for model in &unique_models {
            let total = state
                .totals
                .get(model)
                .and_then(|kinds| kinds.get(&kind))
                .copied()
                .unwrap_or(0);
            let active = state
                .active
                .get(&(model.clone(), kind))
                .copied()
                .unwrap_or(0);
            if active >= total {
                return Err(CapacityRefused {
                    model: model.clone(),
                    kind,
                });
            }
        }
        for model in &unique_models {
            *state.active.entry((model.clone(), kind)).or_default() += 1;
        }
        Ok(CapacityLease {
            tracker: Arc::clone(self),
            kind,
            models: unique_models,
        })
    }
}

/// Held slots for one accepted unit of work; dropping it frees the slots.
#[derive(Debug)]
pub struct CapacityLease {
    tracker: Arc<CapacityTracker>,
    kind: WorkKind,
    models: Vec<ModelKey>,
}

impl Drop for CapacityLease {
    fn drop(&mut self) {
        let mut state = self
            .tracker
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for model in &self.models {
            if let Some(active) = state.active.get_mut(&(model.clone(), self.kind)) {
                *active = active.saturating_sub(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn model(name: &str) -> ModelKey {
        ModelKey::new(name, "1")
    }

    fn totals() -> FreeCapacity {
        BTreeMap::from([
            (
                model("asr"),
                BTreeMap::from([(WorkKind::Live, 2), (WorkKind::Recording, 1)]),
            ),
            (model("tts"), BTreeMap::from([(WorkKind::Live, 1)])),
        ])
    }

    #[test]
    fn tracker_reports_per_model_kind_slots_and_releases_on_drop() {
        let tracker = Arc::new(CapacityTracker::new(totals()));
        let asr = model("asr");
        let tts = model("tts");
        let lease = tracker
            .try_acquire(WorkKind::Live, &[asr.clone(), tts.clone()])
            .unwrap();
        let free = tracker.free_slots();
        assert_eq!(free[&asr][&WorkKind::Live], 1);
        assert_eq!(free[&tts][&WorkKind::Live], 0);
        assert_eq!(free[&asr][&WorkKind::Recording], 1);

        let refused = tracker
            .try_acquire(WorkKind::Live, &[asr.clone(), tts.clone()])
            .unwrap_err();
        assert_eq!(refused.kind, WorkKind::Live);
        assert_eq!(refused.model, tts);

        // Other kinds have their own slots.
        let recording = tracker.try_acquire(WorkKind::Recording, std::slice::from_ref(&asr));
        assert!(recording.is_ok());
        drop(recording);
        drop(lease);
        let free = tracker.free_slots();
        assert_eq!(free[&asr][&WorkKind::Live], 2);
        assert_eq!(free[&tts][&WorkKind::Live], 1);
    }

    #[test]
    fn missing_capacity_entry_refuses_rather_than_overflowing() {
        let tracker = Arc::new(CapacityTracker::new(FreeCapacity::new()));
        let refused = tracker
            .try_acquire(WorkKind::Live, &[model("asr")])
            .unwrap_err();
        assert_eq!(refused.model, model("asr"));
        assert_eq!(refused.kind, WorkKind::Live);
    }

    #[test]
    fn duplicate_required_models_take_and_release_one_slot() {
        let tracker = Arc::new(CapacityTracker::new(BTreeMap::from([(
            model("asr"),
            BTreeMap::from([(WorkKind::Live, 1)]),
        )])));
        let asr = model("asr");
        let lease = tracker
            .try_acquire(WorkKind::Live, &[asr.clone(), asr.clone()])
            .unwrap();
        assert_eq!(tracker.free_slots()[&asr][&WorkKind::Live], 0);
        assert!(
            tracker
                .try_acquire(WorkKind::Live, std::slice::from_ref(&asr))
                .is_err()
        );
        drop(lease);
        assert_eq!(tracker.free_slots()[&asr][&WorkKind::Live], 1);
    }
}
