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
/// Until remote model execution exists, a session or recording needs every model of
/// its pipeline on one node, so all models of the healthy pipeline are placed together
/// as one unit on a node that can hold their aggregate requirements. Nodes advertising
/// no pipeline are ignored for pipeline identity and hosting. A node already holding
/// models from the pipeline is preferred so load or membership changes do not move
/// loaded models; remaining ties use the node id. Advertised load does not influence
/// placement. Models requested by draining or unhealthy peers remain unplaced.
#[must_use]
pub fn compute_placement(
    state: &ClusterState,
    now_ms: u64,
    requests: &BTreeMap<ModelKey, ModelRequirements>,
) -> PlacementPlan {
    if requests.is_empty() {
        return PlacementPlan::default();
    }
    let nodes = state.healthy_nodes(now_ms);
    let pipeline_nodes: Vec<&crate::state::NodeAdvertisement> = nodes
        .iter()
        .copied()
        .filter(|advertisement| !advertisement.desired_models.is_empty())
        .collect();
    let pipelines: BTreeSet<BTreeSet<ModelKey>> = pipeline_nodes
        .iter()
        .map(|advertisement| advertisement.desired_models.keys().cloned().collect())
        .collect();
    if pipelines.len() > 1 {
        return PlacementPlan {
            placements: requests
                .keys()
                .map(|model| (model.clone(), Placement::default()))
                .collect(),
        };
    }
    let (effective_requests, host_nodes) = if pipeline_nodes.is_empty() {
        if !state.desired_models(now_ms).is_empty() {
            return PlacementPlan {
                placements: requests
                    .keys()
                    .map(|model| (model.clone(), Placement::default()))
                    .collect(),
            };
        }
        (requests.clone(), nodes)
    } else {
        let mut healthy = BTreeMap::<ModelKey, ModelRequirements>::new();
        for advertisement in &pipeline_nodes {
            for (model, requirements) in &advertisement.desired_models {
                healthy
                    .entry(model.clone())
                    .and_modify(|existing| {
                        existing.memory_mb = existing.memory_mb.max(requirements.memory_mb);
                        existing.gpu_memory_mb =
                            existing.gpu_memory_mb.max(requirements.gpu_memory_mb);
                    })
                    .or_insert(*requirements);
            }
        }
        (healthy, pipeline_nodes)
    };
    let all_models: BTreeSet<ModelKey> = requests
        .keys()
        .chain(effective_requests.keys())
        .cloned()
        .collect();
    let mut placements: BTreeMap<ModelKey, Placement> = all_models
        .into_iter()
        .map(|model| (model, Placement::default()))
        .collect();
    let group = ModelRequirements {
        memory_mb: effective_requests
            .values()
            .fold(0, |total, model| total.saturating_add(model.memory_mb)),
        gpu_memory_mb: effective_requests
            .values()
            .fold(0, |total, model| total.saturating_add(model.gpu_memory_mb)),
    };
    let mut eligible: Vec<&crate::state::NodeAdvertisement> = host_nodes
        .iter()
        .copied()
        .filter(|advertisement| group.fits(&advertisement.hardware))
        .collect();
    eligible.sort_by(|left, right| {
        let left_loaded = effective_requests
            .keys()
            .filter(|model| left.loaded_models.contains(*model))
            .count();
        let right_loaded = effective_requests
            .keys()
            .filter(|model| right.loaded_models.contains(*model))
            .count();
        right_loaded
            .cmp(&left_loaded)
            .then_with(|| left.id.cmp(&right.id))
    });
    let Some(primary) = eligible.first() else {
        return PlacementPlan { placements };
    };
    let primary_id = primary.id.clone();
    for model in effective_requests.keys() {
        let mut fallbacks = eligible[1..].to_vec();
        fallbacks.sort_by(|left, right| {
            rendezvous_score(model, &right.id)
                .cmp(&rendezvous_score(model, &left.id))
                .then_with(|| left.id.cmp(&right.id))
        });
        let mut order = Vec::with_capacity(eligible.len());
        order.push(primary_id.clone());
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
    fn two_model_pipeline_is_colocated_on_one_node() {
        let mut view = state(node("a", 8_192, 8_192));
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
        view.receive(envelope, 100).unwrap();
        let two_models = BTreeMap::from([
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
                    gpu_memory_mb: 0,
                },
            ),
        ]);
        let plan = compute_placement(&view, 100, &two_models);
        let asr = plan.primary(&ModelKey::new("asr", "1")).unwrap();
        let tts = plan.primary(&ModelKey::new("tts", "1")).unwrap();
        assert_eq!(asr, tts, "both pipeline models must share one primary node");
    }

    #[test]
    fn joining_node_does_not_move_loaded_pipeline() {
        let single = state(node("a", 8_192, 8_192));
        let plan = compute_placement(&single, 100, &requests());
        let local_plan = rebalance_for_local(&single, &plan);
        assert_eq!(local_plan.load.len(), 3);
        assert!(local_plan.unload.is_empty());

        let mut joined = single.clone();
        joined.update_local(|ad| {
            ad.loaded_models = requests().keys().cloned().collect();
        });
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
        assert_eq!(
            plan.desired_for(joined.local_node()),
            requests().keys().cloned().collect::<BTreeSet<_>>()
        );
        let b_id = NodeId::from_endpoint_id(second_key.public());
        assert!(plan.desired_for(&b_id).is_empty());
        assert_eq!(
            rebalance_for_local(&joined, &plan),
            RebalancePlan::default()
        );

        joined.update_local(|ad| ad.draining = true);
        let drained = compute_placement(&joined, 100, &requests());
        assert!(drained.desired_for(joined.local_node()).is_empty());
        assert_eq!(
            drained.desired_for(&b_id),
            requests().keys().cloned().collect::<BTreeSet<_>>()
        );
    }

    #[test]
    fn load_changes_do_not_move_models() {
        let mut view = state(node("a", 8_192, 0));
        let second_key = iroh::SecretKey::from_bytes(&[1; 32]);
        let mut second = node("b", 8_192, 0);
        second.id = NodeId::from_endpoint_id(second_key.public());
        let second_id = second.id.clone();
        let envelope = crate::state::ClusterEnvelope::seal(
            &second_key,
            1,
            1,
            crate::state::ClusterMessage::Advertisement(second.clone()),
            Some(b"secret"),
        )
        .unwrap();
        view.receive(envelope, 100).unwrap();
        let two_models = BTreeMap::from([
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
                    gpu_memory_mb: 0,
                },
            ),
        ]);
        let plan = compute_placement(&view, 100, &two_models);
        let primary = plan.primary(&ModelKey::new("asr", "1")).unwrap().clone();
        let busy = NodeLoad {
            active_requests: 100,
            queued_requests: 25,
        };
        if primary == *view.local_node() {
            view.update_local(|ad| ad.load = busy);
        } else {
            assert_eq!(primary, second_id);
            let mut updated = second;
            updated.load = busy;
            let envelope = crate::state::ClusterEnvelope::seal(
                &second_key,
                1,
                2,
                crate::state::ClusterMessage::Advertisement(updated),
                Some(b"secret"),
            )
            .unwrap();
            view.receive(envelope, 110).unwrap();
        }
        let after = compute_placement(&view, 120, &two_models);
        assert_eq!(after, plan, "high load must not move a model");
        assert!(rebalance_for_local(&view, &after).unload.is_empty());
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
        let small = state(node("small", 2_048, 4_096));
        let plan = compute_placement(&small, 100, &requests());
        assert_eq!(
            plan.unplaced_models().len(),
            requests().len(),
            "a pipeline that does not fit wholly must not be placed partially"
        );

        let large = state(node("large", 4_096, 4_096));
        let plan = compute_placement(&large, 100, &requests());
        assert!(plan.unplaced_models().is_empty());
        let primary = plan.primary(&ModelKey::new("asr", "1")).unwrap();
        for model in requests().keys() {
            assert_eq!(plan.primary(model), Some(primary));
        }
    }

    #[test]
    fn mixed_pipeline_identity_or_versions_refuse_placement() {
        let asr_one = ModelKey::new("asr", "1");
        let asr_two = ModelKey::new("asr", "2");
        let requirements = ModelRequirements {
            memory_mb: 512,
            gpu_memory_mb: 0,
        };
        let mut local = node("a", 8_192, 0);
        local.desired_models.insert(asr_one.clone(), requirements);
        let mut view = state(local);
        let second_key = iroh::SecretKey::from_bytes(&[1; 32]);
        let mut second = node("b", 8_192, 0);
        second.id = NodeId::from_endpoint_id(second_key.public());
        second.desired_models.insert(asr_two.clone(), requirements);
        let envelope = crate::state::ClusterEnvelope::seal(
            &second_key,
            1,
            1,
            crate::state::ClusterMessage::Advertisement(second),
            Some(b"secret"),
        )
        .unwrap();
        view.receive(envelope, 100).unwrap();
        let requested = BTreeMap::from([
            (asr_one.clone(), requirements),
            (asr_two.clone(), requirements),
        ]);
        let plan = compute_placement(&view, 100, &requested);
        assert_eq!(
            plan.unplaced_models().len(),
            requested.len(),
            "mixed pipeline versions must not be placed or retried as one pipeline"
        );
        assert!(plan.primary(&asr_one).is_none());
        assert!(plan.primary(&asr_two).is_none());
    }

    #[test]
    fn draining_old_pipeline_does_not_assign_foreign_version_to_healthy_node() {
        let requirements = ModelRequirements {
            memory_mb: 512,
            gpu_memory_mb: 0,
        };
        let old_model = ModelKey::new("asr", "1");
        let new_model = ModelKey::new("asr", "2");
        let mut old = node("old", 8_192, 0);
        old.desired_models.insert(old_model.clone(), requirements);
        old.draining = true;
        let mut view = state(old);
        let new_key = iroh::SecretKey::from_bytes(&[1; 32]);
        let mut new = node("new", 8_192, 0);
        new.id = NodeId::from_endpoint_id(new_key.public());
        let new_id = new.id.clone();
        new.desired_models.insert(new_model.clone(), requirements);
        let envelope = crate::state::ClusterEnvelope::seal(
            &new_key,
            1,
            1,
            crate::state::ClusterMessage::Advertisement(new),
            Some(b"secret"),
        )
        .unwrap();
        view.receive(envelope, 100).unwrap();
        let requests = view.desired_models(100);
        assert!(requests.contains_key(&old_model));
        assert!(requests.contains_key(&new_model));

        let plan = compute_placement(&view, 100, &requests);
        assert_eq!(
            plan.primary(&new_model),
            Some(&new_id),
            "healthy new-version node must host its own pipeline"
        );
        assert!(
            plan.primary(&old_model).is_none(),
            "draining peer's old pipeline version must not be assigned to the healthy node"
        );
        assert_eq!(
            plan.placement(&new_model).unwrap().nodes,
            vec![new_id],
            "only healthy pipeline nodes may host the pipeline"
        );
    }

    #[test]
    fn healthy_empty_pipeline_node_does_not_block_or_host_placement() {
        let requirements = ModelRequirements {
            memory_mb: 512,
            gpu_memory_mb: 0,
        };
        let model = ModelKey::new("asr", "2");
        let mut local = node("a", 8_192, 0);
        local.desired_models.insert(model.clone(), requirements);
        let local_id = local.id.clone();
        let mut view = state(local);
        let empty_key = iroh::SecretKey::from_bytes(&[1; 32]);
        let mut empty = node("api", 8_192, 0);
        empty.id = NodeId::from_endpoint_id(empty_key.public());
        let envelope = crate::state::ClusterEnvelope::seal(
            &empty_key,
            1,
            1,
            crate::state::ClusterMessage::Advertisement(empty),
            Some(b"secret"),
        )
        .unwrap();
        view.receive(envelope, 100).unwrap();
        let requests = view.desired_models(100);
        assert_eq!(requests.keys().collect::<Vec<_>>(), vec![&model]);

        let plan = compute_placement(&view, 100, &requests);
        assert_eq!(plan.primary(&model), Some(&local_id));
        assert_eq!(
            plan.placement(&model).unwrap().nodes,
            vec![local_id],
            "a healthy node advertising no pipeline must not be a model host"
        );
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
