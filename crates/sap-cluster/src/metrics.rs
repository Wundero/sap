//! Per-model cluster metrics: copies, free slots, refused work, and moves.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::capacity::WorkKind;
use crate::id::ModelKey;
use crate::placement::PlacementPlan;
use crate::state::ClusterState;

/// Snapshot of metrics for one model.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ModelMetrics {
    /// Planned replica copies from the current placement plan.
    pub copies: usize,
    /// Copies currently advertised as loaded on fresh nodes.
    pub loaded_copies: usize,
    /// Total advertised free slots per work kind across healthy nodes.
    pub free_slots: BTreeMap<WorkKind, u32>,
    /// Number of capacity refusals observed for this model.
    pub refused_work: u64,
    /// Number of placement changes after the model was first placed.
    pub moves: u64,
}

/// Cluster-wide per-model metrics snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ClusterMetrics {
    /// Metrics keyed by model version.
    pub models: BTreeMap<ModelKey, ModelMetrics>,
}

#[derive(Debug, Default)]
pub(crate) struct MetricsTracker {
    refused: Mutex<BTreeMap<ModelKey, u64>>,
    moves: Mutex<BTreeMap<ModelKey, u64>>,
}

impl MetricsTracker {
    pub(crate) fn record_refusal(&self, models: &[ModelKey]) {
        let unique: BTreeSet<&ModelKey> = models.iter().collect();
        let mut refused = self
            .refused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for model in unique {
            *refused.entry(model.clone()).or_default() += 1;
        }
    }

    pub(crate) fn record_placement_change(&self, old: &PlacementPlan, new: &PlacementPlan) {
        let mut moves = self
            .moves
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let models: BTreeSet<&ModelKey> =
            old.placements.keys().chain(new.placements.keys()).collect();
        for model in models {
            let Some(previous) = old.placement(model) else {
                continue;
            };
            let next_nodes: &[crate::id::NodeId] = new
                .placement(model)
                .map_or(&[], |placement| placement.nodes.as_slice());
            if previous.nodes.as_slice() == next_nodes {
                continue;
            }
            *moves.entry(model.clone()).or_default() += 1;
        }
    }

    pub(crate) fn snapshot(
        &self,
        state: &ClusterState,
        plan: &PlacementPlan,
        now_ms: u64,
    ) -> ClusterMetrics {
        let refused = self
            .refused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let moves = self
            .moves
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut models: BTreeSet<ModelKey> = plan.placements.keys().cloned().collect();
        models.extend(state.desired_models(now_ms).into_keys());
        models.extend(refused.keys().cloned());
        models.extend(moves.keys().cloned());
        let healthy = state.healthy_nodes(now_ms);
        let known = state.known_nodes();
        let snapshot = models
            .into_iter()
            .map(|model| {
                let placement = plan.placement(&model);
                let copies = placement.map_or(0, |placement| placement.nodes.len());
                let loaded_copies = known
                    .iter()
                    .filter(|node| {
                        state
                            .advertisement(node, now_ms)
                            .is_some_and(|ad| ad.loaded_models.contains(&model))
                    })
                    .count();
                let mut free_slots: BTreeMap<WorkKind, u32> = BTreeMap::new();
                for advertisement in &healthy {
                    if let Some(kinds) = advertisement.free_slots.get(&model) {
                        for (kind, free) in kinds {
                            *free_slots.entry(*kind).or_default() = free_slots
                                .get(kind)
                                .copied()
                                .unwrap_or(0)
                                .saturating_add(*free);
                        }
                    }
                }
                let metrics = ModelMetrics {
                    copies,
                    loaded_copies,
                    free_slots,
                    refused_work: refused.get(&model).copied().unwrap_or(0),
                    moves: moves.get(&model).copied().unwrap_or(0),
                };
                (model, metrics)
            })
            .collect();
        ClusterMetrics { models: snapshot }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use iroh::SecretKey;

    use super::*;
    use crate::id::NodeId;
    use crate::placement::Placement;
    use crate::state::{
        AdmissionPolicy, ClusterEnvelope, ClusterMessage, Hardware, ModelRequirements,
        NodeAdvertisement, NodeLoad,
    };

    fn key(byte: u8) -> SecretKey {
        SecretKey::from_bytes(&[byte; 32])
    }

    fn node_id(byte: u8) -> NodeId {
        NodeId::from_endpoint_id(key(byte).public())
    }

    fn ad(byte: u8, loaded: bool, free: u32) -> NodeAdvertisement {
        let model = ModelKey::new("asr", "1");
        NodeAdvertisement {
            id: node_id(byte),
            hardware: Hardware {
                cpu_cores: 4,
                memory_mb: 4_096,
                gpus: Vec::new(),
            },
            loaded_models: if loaded {
                BTreeSet::from([model.clone()])
            } else {
                BTreeSet::new()
            },
            load: NodeLoad::default(),
            desired_models: BTreeMap::from([(
                model.clone(),
                ModelRequirements {
                    memory_mb: 256,
                    gpu_memory_mb: 0,
                    policy: Default::default(),
                },
            )]),
            draining: false,
            free_slots: BTreeMap::from([(
                model,
                BTreeMap::from([(WorkKind::Live, free), (WorkKind::Recording, free + 1)]),
            )]),
            zone: None,
        }
    }

    #[test]
    fn snapshot_reports_copies_loaded_free_slots_refusals_and_moves() {
        let model = ModelKey::new("asr", "1");
        let mut state = ClusterState::new(
            ad(1, true, 3),
            AdmissionPolicy::new([node_id(2)], None).unwrap(),
            1_000,
        )
        .unwrap();
        let peer = ClusterEnvelope::seal(
            &key(2),
            1,
            1,
            ClusterMessage::Advertisement(ad(2, true, 5)),
            None,
        )
        .unwrap();
        state.receive(peer, 100).unwrap();
        let plan = PlacementPlan {
            placements: BTreeMap::from([(
                model.clone(),
                Placement::new(vec![node_id(1), node_id(2)]),
            )]),
        };
        let tracker = MetricsTracker::default();
        tracker.record_refusal(&[model.clone(), model.clone()]);
        tracker.record_refusal(std::slice::from_ref(&model));
        tracker.record_placement_change(
            &PlacementPlan {
                placements: BTreeMap::from([(model.clone(), Placement::new(vec![node_id(1)]))]),
            },
            &plan,
        );
        tracker.record_placement_change(&plan, &plan);

        let metrics = tracker.snapshot(&state, &plan, 150);
        let entry = &metrics.models[&model];
        assert_eq!(entry.copies, 2);
        assert_eq!(entry.loaded_copies, 2);
        assert_eq!(entry.free_slots[&WorkKind::Live], 8);
        assert_eq!(entry.free_slots[&WorkKind::Recording], 10);
        assert_eq!(entry.refused_work, 2);
        assert_eq!(entry.moves, 1);
    }

    #[test]
    fn initial_placement_and_identical_plans_do_not_count_as_moves() {
        let model = ModelKey::new("asr", "1");
        let tracker = MetricsTracker::default();
        let empty = PlacementPlan::default();
        let first = PlacementPlan {
            placements: BTreeMap::from([(model.clone(), Placement::new(vec![node_id(1)]))]),
        };
        tracker.record_placement_change(&empty, &first);
        assert_eq!(
            tracker
                .moves
                .lock()
                .unwrap()
                .get(&model)
                .copied()
                .unwrap_or(0),
            0
        );
        tracker.record_placement_change(&first, &first);
        assert_eq!(
            tracker
                .moves
                .lock()
                .unwrap()
                .get(&model)
                .copied()
                .unwrap_or(0),
            0
        );
        let moved = PlacementPlan {
            placements: BTreeMap::from([(model.clone(), Placement::new(vec![node_id(2)]))]),
        };
        tracker.record_placement_change(&first, &moved);
        assert_eq!(
            tracker
                .moves
                .lock()
                .unwrap()
                .get(&model)
                .copied()
                .unwrap_or(0),
            1
        );
    }

    #[test]
    fn moves_count_removal_unplacement_and_reappearance() {
        let model = ModelKey::new("asr", "1");
        let tracker = MetricsTracker::default();
        let placed = PlacementPlan {
            placements: BTreeMap::from([(model.clone(), Placement::new(vec![node_id(1)]))]),
        };
        let unplaced = PlacementPlan {
            placements: BTreeMap::from([(model.clone(), Placement::new(Vec::new()))]),
        };
        let removed = PlacementPlan::default();

        // First-ever placement is not a move.
        tracker.record_placement_change(&PlacementPlan::default(), &placed);
        assert_eq!(
            tracker
                .moves
                .lock()
                .unwrap()
                .get(&model)
                .copied()
                .unwrap_or(0),
            0
        );

        // Transition to an empty placement counts as a move.
        tracker.record_placement_change(&placed, &unplaced);
        assert_eq!(
            tracker
                .moves
                .lock()
                .unwrap()
                .get(&model)
                .copied()
                .unwrap_or(0),
            1
        );

        // Removal from the plan counts as a move.
        tracker.record_placement_change(&placed, &removed);
        assert_eq!(
            tracker
                .moves
                .lock()
                .unwrap()
                .get(&model)
                .copied()
                .unwrap_or(0),
            2
        );

        // Reappearing after being known-but-empty counts as a move.
        tracker.record_placement_change(&unplaced, &placed);
        assert_eq!(
            tracker
                .moves
                .lock()
                .unwrap()
                .get(&model)
                .copied()
                .unwrap_or(0),
            3
        );

        // Load-only changes leave the node set identical and do not move.
        tracker.record_placement_change(&placed, &placed);
        assert_eq!(
            tracker
                .moves
                .lock()
                .unwrap()
                .get(&model)
                .copied()
                .unwrap_or(0),
            3
        );
    }
}
