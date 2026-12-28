//! Deterministic, hardware-aware model placement and rebalancing.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::id::{ModelKey, NodeId};
use crate::state::{ClusterState, ModelRequirements};

/// Ordered list of nodes that can serve a model or session, primary first.
///
/// Keeping this as an ordered list leaves room for future replica/failover policies
/// without changing the placement data model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Placement {
    /// Candidate nodes, with the active node first.
    pub nodes: Vec<NodeId>,
}

impl Placement {
    /// Creates a placement from an ordered candidate list.
    #[must_use]
    pub fn new(nodes: Vec<NodeId>) -> Self {
        Self { nodes }
    }

    /// Returns the active node, when one is eligible.
    #[must_use]
    pub fn primary(&self) -> Option<&NodeId> {
        self.nodes.first()
    }

    /// Returns whether no node can host the model or session.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// Placement for every requested model version.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlacementPlan {
    /// Model placements keyed by immutable model identity.
    pub placements: BTreeMap<ModelKey, Placement>,
}

impl PlacementPlan {
    /// Returns the placement for one model.
    #[must_use]
    pub fn placement(&self, model: &ModelKey) -> Option<&Placement> {
        self.placements.get(model)
    }

    /// Returns the active node for a model, if placed.
    #[must_use]
    pub fn primary(&self, model: &ModelKey) -> Option<&NodeId> {
        self.placements.get(model).and_then(Placement::primary)
    }

    /// Returns the models whose active node is `node`.
    #[must_use]
    pub fn desired_for(&self, node: &NodeId) -> BTreeSet<ModelKey> {
        self.placements
            .iter()
            .filter(|(_, placement)| placement.primary() == Some(node))
            .map(|(model, _)| model.clone())
            .collect()
    }

    /// Returns models that have no eligible node.
    #[must_use]
    pub fn unplaced_models(&self) -> Vec<ModelKey> {
        self.placements
            .iter()
            .filter(|(_, placement)| placement.is_empty())
            .map(|(model, _)| model.clone())
            .collect()
    }
}

/// Local load/unload actions needed to converge on a placement plan.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RebalancePlan {
    /// Models this node should load.
    pub load: Vec<ModelKey>,
    /// Models this node should unload.
    pub unload: Vec<ModelKey>,
}

impl RebalancePlan {
    /// Returns whether the node is already converged.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.load.is_empty() && self.unload.is_empty()
    }
}

/// Computes deterministic placement for the requested models over healthy nodes.
///
/// Every node derives the same plan from the same advertised view. Models are
/// assigned greedily by least assigned-model count, then advertised load, then node
/// id; capability requirements filter nodes first. Because assignment is recomputed
/// from scratch without depending on previously loaded models, concurrent nodes
/// converge on the same plan instead of racing.
#[must_use]
pub fn compute_placement(
    state: &ClusterState,
    now_ms: u64,
    requests: &BTreeMap<ModelKey, ModelRequirements>,
) -> PlacementPlan {
    let nodes = state.healthy_nodes(now_ms);
    #[derive(Default)]
    struct Usage {
        models: usize,
        memory_mb: u64,
        gpu_memory_mb: u64,
    }
    let mut usage: BTreeMap<NodeId, Usage> = nodes
        .iter()
        .map(|advertisement| (advertisement.id.clone(), Usage::default()))
        .collect();
    let mut placements = BTreeMap::new();
    for (model, requirements) in requests {
        let mut eligible: Vec<&crate::state::NodeAdvertisement> = nodes
            .iter()
            .copied()
            .filter(|advertisement| {
                if !requirements.fits(&advertisement.hardware) {
                    return false;
                }
                let used = usage.get(&advertisement.id);
                let used_memory = used.map_or(0, |usage| usage.memory_mb);
                let used_gpu = used.map_or(0, |usage| usage.gpu_memory_mb);
                used_memory.saturating_add(requirements.memory_mb)
                    <= advertisement.hardware.memory_mb
                    && (requirements.gpu_memory_mb == 0
                        || used_gpu.saturating_add(requirements.gpu_memory_mb)
                            <= advertisement.hardware.max_gpu_memory_mb())
            })
            .collect();
        eligible.sort_by(|left, right| {
            let left_key = (
                usage.get(&left.id).map_or(0, |usage| usage.models),
                left.load.total(),
                &left.id,
            );
            let right_key = (
                usage.get(&right.id).map_or(0, |usage| usage.models),
                right.load.total(),
                &right.id,
            );
            left_key.cmp(&right_key)
        });
        let Some(primary) = eligible.first() else {
            placements.insert(model.clone(), Placement::default());
            continue;
        };
        let primary_id = primary.id.clone();
        if let Some(usage) = usage.get_mut(&primary_id) {
            usage.models += 1;
            usage.memory_mb = usage.memory_mb.saturating_add(requirements.memory_mb);
            usage.gpu_memory_mb = usage
                .gpu_memory_mb
                .saturating_add(requirements.gpu_memory_mb);
        }
        let mut fallbacks = eligible[1..].to_vec();
        fallbacks.sort_by(|left, right| {
            rendezvous_score(model, &right.id)
                .cmp(&rendezvous_score(model, &left.id))
                .then_with(|| left.id.cmp(&right.id))
        });
        let mut order = Vec::with_capacity(eligible.len());
        order.push(primary_id);
        order.extend(fallbacks.into_iter().map(|node| node.id.clone()));
        placements.insert(model.clone(), Placement::new(order));
    }
    PlacementPlan { placements }
}

/// Computes local load/unload actions needed to reach the plan.
#[must_use]
pub fn rebalance_for_local(state: &ClusterState, plan: &PlacementPlan) -> RebalancePlan {
    let local = state.local_node();
    let loaded = &state.local_advertisement().loaded_models;
    let desired = plan.desired_for(local);
    RebalancePlan {
        load: desired.difference(loaded).cloned().collect(),
        unload: loaded.difference(&desired).cloned().collect(),
    }
}

fn rendezvous_score(model: &ModelKey, node: &NodeId) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"sap-cluster-placement-v1\0");
    hasher.update(model.id.as_bytes());
    hasher.update([0]);
    hasher.update(model.version.as_bytes());
    hasher.update([0]);
    hasher.update(node.as_str().as_bytes());
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AdmissionPolicy, Hardware, NodeAdvertisement, NodeLoad};

    fn node(name: &str, memory_mb: u64, gpu_mb: u64) -> NodeAdvertisement {
        NodeAdvertisement {
            id: NodeId::new(name).unwrap(),
            hardware: Hardware {
                cpu_cores: 8,
                memory_mb,
                gpus: if gpu_mb == 0 {
                    Vec::new()
                } else {
                    vec![crate::state::GpuDevice {
                        name: "gpu-0".into(),
                        memory_mb: gpu_mb,
                    }]
                },
            },
            loaded_models: BTreeSet::new(),
            load: NodeLoad::default(),
            desired_models: BTreeMap::new(),
            draining: false,
        }
    }

    fn state(local: NodeAdvertisement) -> ClusterState {
        ClusterState::new(
            local,
            AdmissionPolicy::new(Vec::new(), Some("secret".into())).unwrap(),
            1_000,
        )
        .unwrap()
    }

    fn requests() -> BTreeMap<ModelKey, ModelRequirements> {
        BTreeMap::from([
            (
                ModelKey::new("asr", "1"),
                ModelRequirements {
                    memory_mb: 1_024,
                    gpu_memory_mb: 0,
                },
            ),
            (
                ModelKey::new("tts", "1"),
                ModelRequirements {
                    memory_mb: 1_024,
                    gpu_memory_mb: 4_096,
                },
            ),
            (
                ModelKey::new("diar", "1"),
                ModelRequirements {
                    memory_mb: 1_024,
                    gpu_memory_mb: 0,
                },
            ),
        ])
    }

    #[test]
    fn places_gpu_models_only_on_nodes_with_enough_hardware() {
        let mut view = state(node("cpu", 8_192, 0));
        assert_eq!(
            compute_placement(&view, 100, &requests()).primary(&ModelKey::new("tts", "1")),
            None
        );
        let gpu = node("gpu", 8_192, 8_192);
        // Insert a remote advertisement through the same admission path.
        let secret_key = iroh::SecretKey::from_bytes(&[3; 32]);
        let gpu_ad = NodeAdvertisement {
            id: NodeId::from_endpoint_id(secret_key.public()),
            ..gpu
        };
        let envelope = crate::state::ClusterEnvelope::seal(
            &secret_key,
            1,
            1,
            crate::state::ClusterMessage::Advertisement(gpu_ad),
            Some(b"secret"),
        )
        .unwrap();
        view.receive(envelope, 100).unwrap();
        let plan = compute_placement(&view, 100, &requests());
        let tts = plan.placement(&ModelKey::new("tts", "1")).unwrap();
        assert_eq!(tts.primary(), Some(&view.known_nodes()[1]));
        assert!(plan.unplaced_models().is_empty());
    }

    #[test]
    fn joining_node_rebalances_models_and_old_node_unloads() {
        let single = state(node("a", 8_192, 8_192));
        let plan = compute_placement(&single, 100, &requests());
        let local_plan = rebalance_for_local(&single, &plan);
        assert_eq!(local_plan.load.len(), 3);
        assert!(local_plan.unload.is_empty());

        let mut joined = single.clone();
        let second_key = iroh::SecretKey::from_bytes(&[1; 32]);
        let mut second = node("b", 8_192, 8_192);
        second.id = NodeId::from_endpoint_id(second_key.public());
        let envelope = crate::state::ClusterEnvelope::seal(
            &second_key,
            1,
            1,
            crate::state::ClusterMessage::Advertisement(second),
            Some(b"secret"),
        )
        .unwrap();
        joined.receive(envelope, 100).unwrap();
        let plan = compute_placement(&joined, 100, &requests());
        for model in requests().keys() {
            assert!(plan.primary(model).is_some());
        }
        let a_models = plan.desired_for(joined.local_node());
        let b_id = NodeId::from_endpoint_id(second_key.public());
        let b_models = plan.desired_for(&b_id);
        assert!(!a_models.is_empty() && !b_models.is_empty());
        assert_eq!(a_models.len() + b_models.len(), 3);
        assert_eq!(a_models.intersection(&b_models).count(), 0);

        // Simulate node A having loaded all three before B joined.
        joined.update_local(|ad| {
            ad.loaded_models = requests().keys().cloned().collect();
        });
        let rebalance = rebalance_for_local(&joined, &plan);
        assert_eq!(
            rebalance.unload.iter().cloned().collect::<BTreeSet<_>>(),
            b_models
        );
        assert!(rebalance.load.is_empty());
    }

    #[test]
    fn leaving_node_moves_all_assignments_back_to_remaining_node() {
        let mut view = state(node("a", 8_192, 8_192));
        let second_key = iroh::SecretKey::from_bytes(&[1; 32]);
        let mut second = node("b", 8_192, 8_192);
        second.id = NodeId::from_endpoint_id(second_key.public());
        let ad = crate::state::ClusterEnvelope::seal(
            &second_key,
            1,
            1,
            crate::state::ClusterMessage::Advertisement(second),
            Some(b"secret"),
        )
        .unwrap();
        view.receive(ad, 100).unwrap();
        let leave = crate::state::ClusterEnvelope::seal(
            &second_key,
            1,
            2,
            crate::state::ClusterMessage::Leave { reason: None },
            Some(b"secret"),
        )
        .unwrap();
        view.receive(leave, 200).unwrap();
        let plan = compute_placement(&view, 200, &requests());
        assert_eq!(
            plan.desired_for(view.local_node()),
            requests().keys().cloned().collect()
        );
    }

    #[test]
    fn placement_accounts_for_aggregate_model_memory() {
        let view = state(node("small", 2_048, 0));
        let plan = compute_placement(&view, 100, &requests());
        let placed = plan
            .placements
            .values()
            .filter(|placement| placement.primary().is_some())
            .count();
        assert_eq!(placed, 2);
        assert_eq!(plan.unplaced_models().len(), 1);
    }

    #[test]
    fn placement_is_deterministic_across_nodes() {
        let mut one = state(node("a", 8_192, 0));
        let second_key = iroh::SecretKey::from_bytes(&[2; 32]);
        let mut second = node("b", 8_192, 0);
        second.id = NodeId::from_endpoint_id(second_key.public());
        let envelope = crate::state::ClusterEnvelope::seal(
            &second_key,
            1,
            1,
            crate::state::ClusterMessage::Advertisement(second),
            Some(b"secret"),
        )
        .unwrap();
        one.receive(envelope, 100).unwrap();
        let plan_one = compute_placement(&one, 100, &requests());
        let plan_two = compute_placement(&one, 100, &requests());
        assert_eq!(plan_one, plan_two);
    }
}
