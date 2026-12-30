//! Deterministic, hardware-aware model placement and rebalancing.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::id::{ModelKey, NodeId};
use crate::state::{ClusterState, ModelRequirements, ReplicaCount};

/// Nodes that actively hold a model or serve a session.
///
/// `nodes` contains only assigned replicas (or eligible session hosts), ordered
/// deterministically. Unassigned hardware-eligible nodes are not listed here; placement
/// recomputes replicas when a node leaves, drains, or stops fitting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Placement {
    /// Assigned replica nodes, ordered deterministically.
    pub nodes: Vec<NodeId>,
}

impl Placement {
    /// Creates a placement from an ordered node list.
    #[must_use]
    pub fn new(nodes: Vec<NodeId>) -> Self {
        Self { nodes }
    }

    /// Returns the first assigned node, when one is eligible.
    #[must_use]
    pub fn primary(&self) -> Option<&NodeId> {
        self.nodes.first()
    }

    /// Returns whether no node can host the model or session.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Returns whether `node` is an assigned host.
    #[must_use]
    pub fn contains(&self, node: &NodeId) -> bool {
        self.nodes.contains(node)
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

    /// Returns the models assigned to `node`, including every replica host.
    #[must_use]
    pub fn desired_for(&self, node: &NodeId) -> BTreeSet<ModelKey> {
        self.placements
            .iter()
            .filter(|(_, placement)| placement.contains(node))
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
/// as one replica unit on nodes that can hold their aggregate requirements. Nodes
/// advertising no pipeline are ignored for pipeline identity and hosting. Each model
/// declares a minimum and maximum copy count; colocated pipeline models use the largest
/// minimum and smallest finite maximum, clamped to the minimum. Existing loaded replicas
/// are kept unless they leave, drain, or no longer fit, then new replicas fill remaining
/// slots preferring distinct zones before deterministic node order. Advertised load does
/// not influence placement. Models requested by draining or unhealthy peers remain
/// unplaced.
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
        return unplaced_plan(requests);
    }
    let (effective_requests, host_nodes) = if pipeline_nodes.is_empty() {
        if !state.desired_models(now_ms).is_empty() {
            return unplaced_plan(requests);
        }
        (requests.clone(), nodes)
    } else {
        let mut healthy = BTreeMap::<ModelKey, ModelRequirements>::new();
        for advertisement in &pipeline_nodes {
            for (model, requirements) in &advertisement.desired_models {
                healthy
                    .entry(model.clone())
                    .and_modify(|existing| existing.merge(requirements))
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
        ..ModelRequirements::default()
    };
    let eligible: Vec<&crate::state::NodeAdvertisement> = host_nodes
        .iter()
        .copied()
        .filter(|advertisement| group.fits(&advertisement.hardware))
        .collect();
    if eligible.is_empty() {
        return PlacementPlan { placements };
    }
    let target = replica_target(&effective_requests, eligible.len());
    if target == 0 {
        return PlacementPlan { placements };
    }
    let selected = select_replicas(&effective_requests, &eligible, target);
    let placement = Placement::new(selected);
    for model in effective_requests.keys() {
        placements.insert(model.clone(), placement.clone());
    }
    PlacementPlan { placements }
}

fn unplaced_plan(requests: &BTreeMap<ModelKey, ModelRequirements>) -> PlacementPlan {
    PlacementPlan {
        placements: requests
            .keys()
            .map(|model| (model.clone(), Placement::default()))
            .collect(),
    }
}

fn replica_target(requests: &BTreeMap<ModelKey, ModelRequirements>, eligible: usize) -> usize {
    if requests.is_empty() || eligible == 0 {
        return 0;
    }
    let min_copies = requests
        .values()
        .map(|requirements| {
            usize::try_from(requirements.policy.min_copies.max(1)).unwrap_or(usize::MAX)
        })
        .max()
        .unwrap_or(1);
    let mut all_capable = true;
    let mut finite_max = usize::MAX;
    for requirements in requests.values() {
        match requirements.policy.max_copies {
            ReplicaCount::AllCapable => {}
            ReplicaCount::Fixed(count) => {
                all_capable = false;
                finite_max = finite_max.min(usize::try_from(count).unwrap_or(usize::MAX));
            }
        }
    }
    let max_copies = if all_capable {
        eligible
    } else {
        finite_max.max(min_copies)
    };
    max_copies.max(min_copies).min(eligible)
}

fn select_replicas(
    requests: &BTreeMap<ModelKey, ModelRequirements>,
    eligible: &[&crate::state::NodeAdvertisement],
    target: usize,
) -> Vec<NodeId> {
    let by_id: BTreeMap<&NodeId, &crate::state::NodeAdvertisement> = eligible
        .iter()
        .map(|advertisement| (&advertisement.id, *advertisement))
        .collect();
    let mut selected: Vec<NodeId> = Vec::with_capacity(target);
    let existing: Vec<&crate::state::NodeAdvertisement> = eligible
        .iter()
        .copied()
        .filter(|advertisement| {
            requests
                .keys()
                .any(|model| advertisement.loaded_models.contains(model))
        })
        .collect();
    if existing.len() > target {
        let mut pool = existing;
        while selected.len() < target {
            let next = pick_replica(&pool, &selected, &by_id, requests);
            selected.push(next.id.clone());
            pool.retain(|advertisement| advertisement.id != next.id);
        }
    } else {
        selected.extend(
            existing
                .iter()
                .map(|advertisement| advertisement.id.clone()),
        );
        let mut pool: Vec<&crate::state::NodeAdvertisement> = eligible
            .iter()
            .copied()
            .filter(|advertisement| !selected.contains(&advertisement.id))
            .collect();
        while selected.len() < target {
            let next = pick_replica(&pool, &selected, &by_id, requests);
            selected.push(next.id.clone());
            pool.retain(|advertisement| advertisement.id != next.id);
        }
    }
    selected.sort();
    selected
}

fn pick_replica<'a>(
    pool: &[&'a crate::state::NodeAdvertisement],
    selected: &[NodeId],
    by_id: &BTreeMap<&NodeId, &'a crate::state::NodeAdvertisement>,
    requests: &BTreeMap<ModelKey, ModelRequirements>,
) -> &'a crate::state::NodeAdvertisement {
    pool.iter()
        .copied()
        .min_by(|left, right| {
            let left_loaded = requests
                .keys()
                .filter(|model| left.loaded_models.contains(*model))
                .count();
            let right_loaded = requests
                .keys()
                .filter(|model| right.loaded_models.contains(*model))
                .count();
            let left_zone = selected_zone_count(left, selected, by_id);
            let right_zone = selected_zone_count(right, selected, by_id);
            right_loaded
                .cmp(&left_loaded)
                .then_with(|| left_zone.cmp(&right_zone))
                .then_with(|| left.id.cmp(&right.id))
        })
        .expect("replica pool is non-empty while target is not reached")
}

fn selected_zone_count(
    candidate: &crate::state::NodeAdvertisement,
    selected: &[NodeId],
    by_id: &BTreeMap<&NodeId, &crate::state::NodeAdvertisement>,
) -> usize {
    selected
        .iter()
        .filter(|node| {
            by_id
                .get(node)
                .is_some_and(|selected| selected.zone == candidate.zone)
        })
        .count()
}

/// Computes local load/unload actions needed to reach the plan.
///
/// A draining node neither loads nor unloads because it keeps its loaded models until
/// it leaves. When a model is no longer assigned locally, unloading waits until every
/// planned replacement has loaded its whole colocated pipeline so a complete new copy
/// exists before any part of the old one disappears.
#[must_use]
pub fn rebalance_for_local(
    state: &ClusterState,
    plan: &PlacementPlan,
    now_ms: u64,
) -> RebalancePlan {
    let local = state.local_node();
    let advertisement = state.local_advertisement();
    if advertisement.draining {
        return RebalancePlan::default();
    }
    let loaded = &advertisement.loaded_models;
    let desired = plan.desired_for(local);
    let unload = loaded
        .difference(&desired)
        .filter(|model| can_unload(state, plan, now_ms, model))
        .cloned()
        .collect();
    RebalancePlan {
        load: desired.difference(loaded).cloned().collect(),
        unload,
    }
}

fn can_unload(state: &ClusterState, plan: &PlacementPlan, now_ms: u64, model: &ModelKey) -> bool {
    let Some(placement) = plan.placement(model) else {
        return true;
    };
    if placement.is_empty() {
        return true;
    }
    let replacement_nodes: BTreeSet<&NodeId> = placement.nodes.iter().collect();
    let colocated: Vec<&ModelKey> = plan
        .placements
        .iter()
        .filter(|(_, candidate)| {
            candidate.nodes.len() == placement.nodes.len()
                && candidate
                    .nodes
                    .iter()
                    .all(|node| replacement_nodes.contains(node))
        })
        .map(|(candidate, _)| candidate)
        .collect();
    placement.nodes.iter().all(|node| {
        state.loaded_models(node, now_ms).is_some_and(|loaded| {
            colocated
                .iter()
                .all(|candidate| loaded.contains(*candidate))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        AdmissionPolicy, Hardware, ModelPolicy, NodeAdvertisement, NodeLoad, ReplicaCount,
    };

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
            free_slots: Default::default(),
            zone: None,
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
                    policy: ModelPolicy::default(),
                },
            ),
            (
                ModelKey::new("tts", "1"),
                ModelRequirements {
                    memory_mb: 1_024,
                    gpu_memory_mb: 4_096,
                    policy: ModelPolicy::default(),
                },
            ),
            (
                ModelKey::new("diar", "1"),
                ModelRequirements {
                    memory_mb: 1_024,
                    gpu_memory_mb: 0,
                    policy: ModelPolicy::default(),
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
                    policy: ModelPolicy::default(),
                },
            ),
            (
                ModelKey::new("tts", "1"),
                ModelRequirements {
                    memory_mb: 1_024,
                    gpu_memory_mb: 0,
                    policy: ModelPolicy::default(),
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
        let local_plan = rebalance_for_local(&single, &plan, 100);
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
            rebalance_for_local(&joined, &plan, 100),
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
                    policy: ModelPolicy::default(),
                },
            ),
            (
                ModelKey::new("tts", "1"),
                ModelRequirements {
                    memory_mb: 1_024,
                    gpu_memory_mb: 0,
                    policy: ModelPolicy::default(),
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
        assert!(rebalance_for_local(&view, &after, 120).unload.is_empty());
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
            policy: ModelPolicy::default(),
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
            policy: ModelPolicy::default(),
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
            policy: ModelPolicy::default(),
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

    fn single_request(policy: ModelPolicy) -> (ModelKey, ModelRequirements) {
        (
            ModelKey::new("asr", "1"),
            ModelRequirements {
                memory_mb: 512,
                gpu_memory_mb: 0,
                policy,
            },
        )
    }

    fn add_peer(
        view: &mut ClusterState,
        byte: u8,
        name: &str,
        zone: Option<&str>,
        memory_mb: u64,
        generation: u64,
        update: impl FnOnce(&mut NodeAdvertisement),
    ) -> NodeId {
        let key = iroh::SecretKey::from_bytes(&[byte; 32]);
        let mut peer = node(name, memory_mb, 0);
        peer.id = NodeId::from_endpoint_id(key.public());
        peer.zone = zone.map(str::to_owned);
        update(&mut peer);
        let envelope = crate::state::ClusterEnvelope::seal(
            &key,
            1,
            generation,
            crate::state::ClusterMessage::Advertisement(peer.clone()),
            Some(b"secret"),
        )
        .unwrap();
        view.receive(envelope, 100).unwrap();
        peer.id
    }

    #[test]
    fn default_policy_places_one_replica_per_model() {
        let mut view = state(node("a", 8_192, 0));
        add_peer(&mut view, 2, "b", None, 8_192, 1, |_| {});
        add_peer(&mut view, 3, "c", None, 8_192, 1, |_| {});
        let requests = BTreeMap::from_iter([single_request(ModelPolicy::default())]);
        let plan = compute_placement(&view, 100, &requests);
        let model = ModelKey::new("asr", "1");
        assert_eq!(plan.placement(&model).unwrap().nodes.len(), 1);
        assert_eq!(
            plan.placement(&model).unwrap().nodes[0],
            *plan.primary(&model).unwrap()
        );
    }

    #[test]
    fn min_max_policy_places_requested_number_of_replicas() {
        let mut view = state(node("a", 8_192, 0));
        add_peer(&mut view, 2, "b", None, 8_192, 1, |_| {});
        add_peer(&mut view, 3, "c", None, 8_192, 1, |_| {});
        add_peer(&mut view, 4, "d", None, 8_192, 1, |_| {});
        let policy = ModelPolicy {
            min_copies: 2,
            max_copies: ReplicaCount::Fixed(2),
        };
        let requests = BTreeMap::from_iter([single_request(policy)]);
        let plan = compute_placement(&view, 100, &requests);
        let model = ModelKey::new("asr", "1");
        assert_eq!(plan.placement(&model).unwrap().nodes.len(), 2);
        let desired: usize = view
            .known_nodes()
            .iter()
            .filter(|node| plan.desired_for(node).contains(&model))
            .count();
        assert_eq!(desired, 2);
    }

    #[test]
    fn all_capable_policy_places_on_every_capable_node() {
        let mut view = state(node("a", 8_192, 0));
        add_peer(&mut view, 2, "b", None, 8_192, 1, |_| {});
        let small = add_peer(&mut view, 3, "c", None, 128, 1, |_| {});
        add_peer(&mut view, 4, "d", None, 8_192, 1, |_| {});
        let requests = BTreeMap::from_iter([single_request(ModelPolicy::all_capable())]);
        let plan = compute_placement(&view, 100, &requests);
        let model = ModelKey::new("asr", "1");
        assert_eq!(plan.placement(&model).unwrap().nodes.len(), 3);
        assert!(plan.desired_for(&small).is_empty());
        for node in view.healthy_nodes(100) {
            if node.hardware.memory_mb >= 512 {
                assert!(plan.desired_for(&node.id).contains(&model));
            }
        }
    }

    #[test]
    fn replicas_spread_across_zones_when_known() {
        let mut local = node("a", 8_192, 0);
        local.zone = Some("zone-a".into());
        let mut view = state(local);
        add_peer(&mut view, 2, "b", Some("zone-a"), 8_192, 1, |_| {});
        add_peer(&mut view, 3, "c", Some("zone-b"), 8_192, 1, |_| {});
        add_peer(&mut view, 4, "d", Some("zone-b"), 8_192, 1, |_| {});
        add_peer(&mut view, 5, "e", Some("zone-c"), 8_192, 1, |_| {});
        add_peer(&mut view, 6, "f", Some("zone-c"), 8_192, 1, |_| {});
        let policy = ModelPolicy::fixed(3);
        let requests = BTreeMap::from_iter([single_request(policy)]);
        let plan = compute_placement(&view, 100, &requests);
        let model = ModelKey::new("asr", "1");
        let zones: BTreeSet<_> = plan
            .placement(&model)
            .unwrap()
            .nodes
            .iter()
            .map(|node| {
                view.advertisement(node, 100)
                    .and_then(|ad| ad.zone.clone())
                    .unwrap()
            })
            .collect();
        assert_eq!(
            zones.len(),
            3,
            "replicas should occupy three distinct zones"
        );
    }

    #[test]
    fn replicas_stay_on_loaded_nodes_across_load_and_joins() {
        let mut local = node("a", 8_192, 0);
        local.loaded_models.insert(ModelKey::new("asr", "1"));
        let local_id = local.id.clone();
        let mut view = state(local);
        let b_id = add_peer(&mut view, 2, "b", None, 8_192, 1, |peer| {
            peer.loaded_models.insert(ModelKey::new("asr", "1"));
        });
        let policy = ModelPolicy::fixed(2);
        let requests = BTreeMap::from_iter([single_request(policy)]);
        let before = compute_placement(&view, 100, &requests);
        let replicas = before
            .placement(&ModelKey::new("asr", "1"))
            .unwrap()
            .nodes
            .clone();
        assert!(replicas.contains(&local_id));
        assert!(replicas.contains(&b_id));

        // A new capable node joins and load changes; loaded replicas stay put.
        add_peer(&mut view, 7, "z", None, 8_192, 1, |_| {});
        view.update_local(|ad| {
            ad.load = NodeLoad {
                active_requests: 1_000,
                queued_requests: 100,
            }
        });
        let after = compute_placement(&view, 120, &requests);
        assert_eq!(
            after, before,
            "load or joining nodes must not move replicas"
        );
        assert!(rebalance_for_local(&view, &after, 120).unload.is_empty());
    }

    #[test]
    fn drain_and_leave_replace_only_affected_replica() {
        let model = ModelKey::new("asr", "1");
        let mut local = node("a", 8_192, 0);
        local.loaded_models.insert(model.clone());
        let local_id = local.id.clone();
        let mut view = state(local);
        let b_id = add_peer(&mut view, 2, "b", None, 8_192, 1, |_| {});
        let c_id = add_peer(&mut view, 3, "c", None, 8_192, 1, |_| {});
        let policy = ModelPolicy::fixed(2);
        let requests = BTreeMap::from_iter([single_request(policy)]);
        let initial = compute_placement(&view, 100, &requests);
        let initial_replicas = initial.placement(&model).unwrap().nodes.clone();
        assert!(initial_replicas.contains(&local_id));
        assert_eq!(initial_replicas.len(), 2);
        let kept = initial_replicas
            .iter()
            .find(|node| **node != local_id)
            .unwrap()
            .clone();
        assert!(kept == b_id || kept == c_id);

        view.update_local(|ad| ad.draining = true);
        let drained = compute_placement(&view, 120, &requests);
        let drained_replicas = drained.placement(&model).unwrap().nodes.clone();
        assert_eq!(drained_replicas.len(), 2);
        assert!(
            drained_replicas.contains(&kept),
            "healthy replica must stay"
        );
        assert!(!drained_replicas.contains(&local_id));
        assert!(drained.desired_for(&local_id).is_empty());

        // A leaving peer replica is replaced on the next capable node.
        let mut after_drain = view.clone();
        after_drain.update_local(|ad| ad.draining = false);
        let leave_byte = if kept == b_id { 2 } else { 3 };
        let leave_key = iroh::SecretKey::from_bytes(&[leave_byte; 32]);
        let leave = crate::state::ClusterEnvelope::seal(
            &leave_key,
            1,
            2,
            crate::state::ClusterMessage::Leave { reason: None },
            Some(b"secret"),
        )
        .unwrap();
        after_drain.receive(leave, 130).unwrap();
        let after_leave = compute_placement(&after_drain, 140, &requests);
        let next_replicas = after_leave.placement(&model).unwrap().nodes.clone();
        assert_eq!(next_replicas.len(), 2);
        assert!(next_replicas.contains(&local_id));
        assert!(!next_replicas.contains(&kept));
    }

    #[test]
    fn fit_loss_waits_for_replacement_load_before_unloading() {
        let local_id = node("a", 8_192, 0).id.clone();
        let mut shrunk = node("a", 128, 0);
        shrunk.loaded_models.insert(ModelKey::new("asr", "1"));
        let mut view = state(shrunk);
        let peer_id = add_peer(&mut view, 2, "b", None, 8_192, 1, |_| {});
        let requests = BTreeMap::from_iter([single_request(ModelPolicy::default())]);
        let model = ModelKey::new("asr", "1");
        let plan = compute_placement(&view, 100, &requests);
        assert_eq!(plan.desired_for(&peer_id), BTreeSet::from([model.clone()]));
        assert!(plan.desired_for(&local_id).is_empty());
        let waiting = rebalance_for_local(&view, &plan, 100);
        assert!(
            waiting.unload.is_empty(),
            "old copy must stay loaded until the replacement loads"
        );

        add_peer(&mut view, 2, "b", None, 8_192, 2, |peer| {
            peer.loaded_models.insert(model.clone());
        });
        let ready = rebalance_for_local(&view, &plan, 100);
        assert_eq!(ready.unload, vec![model]);
    }

    #[test]
    fn multi_model_pipeline_unload_waits_for_complete_replacement() {
        let asr = ModelKey::new("asr", "1");
        let tts = ModelKey::new("tts", "1");
        let mut local = node("a", 128, 0);
        local.loaded_models.extend([asr.clone(), tts.clone()]);
        let mut view = state(local);
        let peer_id = add_peer(&mut view, 2, "b", None, 8_192, 1, |peer| {
            peer.desired_models.extend([
                (
                    asr.clone(),
                    ModelRequirements {
                        memory_mb: 256,
                        gpu_memory_mb: 0,
                        policy: ModelPolicy::default(),
                    },
                ),
                (
                    tts.clone(),
                    ModelRequirements {
                        memory_mb: 256,
                        gpu_memory_mb: 0,
                        policy: ModelPolicy::default(),
                    },
                ),
            ]);
            peer.loaded_models.insert(asr.clone());
        });
        let requests = view.desired_models(100);
        let plan = compute_placement(&view, 100, &requests);
        assert_eq!(plan.placement(&asr).unwrap().nodes, vec![peer_id.clone()]);
        assert_eq!(plan.placement(&tts).unwrap().nodes, vec![peer_id.clone()]);
        let waiting = rebalance_for_local(&view, &plan, 100);
        assert!(
            waiting.unload.is_empty(),
            "partial replacement must not let any pipeline model unload"
        );

        add_peer(&mut view, 2, "b", None, 8_192, 2, |peer| {
            peer.loaded_models.extend([asr.clone(), tts.clone()]);
        });
        let ready = rebalance_for_local(&view, &plan, 100);
        assert_eq!(ready.unload, vec![asr, tts]);
    }

    #[test]
    fn conflicting_pipeline_policies_converge_without_violating_minimums() {
        let mut view = state(node("a", 8_192, 0));
        add_peer(&mut view, 2, "b", None, 8_192, 1, |_| {});
        add_peer(&mut view, 3, "c", None, 8_192, 1, |_| {});
        add_peer(&mut view, 4, "d", None, 8_192, 1, |_| {});
        let a = ModelKey::new("asr", "1");
        let b = ModelKey::new("tts", "1");
        let make = |policy| ModelRequirements {
            memory_mb: 256,
            gpu_memory_mb: 0,
            policy,
        };
        let requests = BTreeMap::from([
            (a.clone(), make(ModelPolicy::fixed(2))),
            (b.clone(), make(ModelPolicy::new(1, ReplicaCount::Fixed(3)))),
        ]);
        let plan = compute_placement(&view, 100, &requests);
        assert_eq!(plan.placement(&a).unwrap().nodes.len(), 2);
        assert_eq!(
            plan.placement(&a).unwrap().nodes,
            plan.placement(&b).unwrap().nodes
        );

        let conflicting = BTreeMap::from([
            (a.clone(), make(ModelPolicy::fixed(2))),
            (b.clone(), make(ModelPolicy::fixed(1))),
        ]);
        let plan = compute_placement(&view, 100, &conflicting);
        assert_eq!(plan.placement(&a).unwrap().nodes.len(), 2);
        assert_eq!(
            plan.placement(&a).unwrap().nodes,
            plan.placement(&b).unwrap().nodes
        );

        let all = BTreeMap::from([
            (a.clone(), make(ModelPolicy::all_capable())),
            (b.clone(), make(ModelPolicy::fixed(2))),
        ]);
        let plan = compute_placement(&view, 100, &all);
        assert_eq!(plan.placement(&a).unwrap().nodes.len(), 2);
        assert_eq!(
            plan.placement(&a).unwrap().nodes,
            plan.placement(&b).unwrap().nodes
        );
    }

    #[test]
    fn trimming_excess_replicas_prefers_more_loaded_models_then_zones() {
        let asr = ModelKey::new("asr", "1");
        let tts = ModelKey::new("tts", "1");
        let mut local = node("a", 8_192, 0);
        local.zone = Some("zone-a".into());
        local.loaded_models.extend([asr.clone(), tts.clone()]);
        let local_id = local.id.clone();
        let mut view = state(local);
        let b_id = add_peer(&mut view, 2, "b", Some("zone-a"), 8_192, 1, |peer| {
            peer.loaded_models.insert(asr.clone());
        });
        let c_id = add_peer(&mut view, 3, "c", Some("zone-b"), 8_192, 1, |peer| {
            peer.loaded_models.insert(tts.clone());
        });
        let requests = BTreeMap::from([
            (
                asr,
                ModelRequirements {
                    memory_mb: 256,
                    gpu_memory_mb: 0,
                    policy: ModelPolicy::fixed(2),
                },
            ),
            (
                tts,
                ModelRequirements {
                    memory_mb: 256,
                    gpu_memory_mb: 0,
                    policy: ModelPolicy::fixed(2),
                },
            ),
        ]);
        let plan = compute_placement(&view, 100, &requests);
        let nodes = plan.primary(&ModelKey::new("asr", "1"));
        let replicas = plan
            .placement(&ModelKey::new("asr", "1"))
            .unwrap()
            .nodes
            .clone();
        assert_eq!(replicas.len(), 2);
        assert!(replicas.contains(&local_id), "most loaded node must stay");
        assert!(replicas.contains(&c_id), "zone spread must beat node id");
        assert!(!replicas.contains(&b_id));
        assert_eq!(nodes, replicas.first());
    }

    #[test]
    fn stale_replacement_loaded_models_are_not_trusted() {
        let model = ModelKey::new("asr", "1");
        let mut shrunk = node("a", 128, 0);
        shrunk.loaded_models.insert(model.clone());
        let mut view = state(shrunk);
        let peer_id = add_peer(&mut view, 2, "b", None, 8_192, 1, |peer| {
            peer.desired_models.insert(
                model.clone(),
                ModelRequirements {
                    memory_mb: 256,
                    gpu_memory_mb: 0,
                    policy: ModelPolicy::default(),
                },
            );
            peer.loaded_models.insert(model.clone());
        });
        let requests = view.desired_models(100);
        let plan = compute_placement(&view, 100, &requests);
        assert_eq!(plan.primary(&model), Some(&peer_id));
        assert!(
            rebalance_for_local(&view, &plan, 500)
                .unload
                .contains(&model),
            "fresh replacement load should unblock unload"
        );
        assert!(
            rebalance_for_local(&view, &plan, 2_000).unload.is_empty(),
            "stale peer advertisement must not unblock unload"
        );
    }
}
