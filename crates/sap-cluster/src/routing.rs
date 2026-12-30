//! Free-slot work routing with two-choice selection and receiver-refusal retry.

use crate::capacity::WorkKind;
use crate::error::ClusterError;
use crate::id::{ModelKey, NodeId};
use crate::placement::PlacementPlan;
use crate::state::{ClusterState, NodeAdvertisement};
use sha2::{Digest, Sha256};

/// Ordered routing decision for one unit of work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteChoice {
    /// Preferred node selected from two random suitable candidates.
    pub node: NodeId,
    /// Free slot count reported by the preferred node for this work.
    pub free_slots: u32,
    /// All suitable nodes ordered for retry when a receiver refuses.
    pub ordered: Vec<NodeId>,
}

/// Returns advertised free slots for all required models and `kind`.
///
/// Missing entries are treated as zero so older nodes remain candidates but rank below
/// nodes that explicitly report free capacity.
#[must_use]
pub fn free_slots_for(
    advertisement: &NodeAdvertisement,
    kind: WorkKind,
    required_models: &[ModelKey],
) -> u32 {
    required_models
        .iter()
        .map(|model| {
            advertisement
                .free_slots
                .get(model)
                .and_then(|kinds| kinds.get(&kind))
                .copied()
                .unwrap_or(0)
        })
        .min()
        .unwrap_or(0)
}

fn hosts(node: &NodeId, plan: Option<&PlacementPlan>, required_models: &[ModelKey]) -> bool {
    if required_models.is_empty() {
        return true;
    }
    let Some(plan) = plan else {
        return false;
    };
    required_models.iter().all(|model| {
        plan.placement(model)
            .is_some_and(|placement| placement.contains(node))
    })
}

fn route_score(request_id: &str, kind: WorkKind, node: &NodeId) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"sap-cluster-route-v1\0");
    hasher.update(request_id.as_bytes());
    hasher.update([0]);
    hasher.update(kind.as_str().as_bytes());
    hasher.update([0]);
    hasher.update(node.as_str().as_bytes());
    hasher.finalize().into()
}

/// Routes one unit of work using two random suitable candidates and the higher free slots.
///
/// Two suitable nodes are sampled deterministically from `request_id` so independent
/// gateways spread load without coordinating. The winner is ordered first, followed by
/// the other sampled node and then remaining suitable nodes for retry after refusals.
/// Session ownership does not use this free-slot choice; [`crate::SessionRouter`] picks
/// owners by rendezvous hash over placement replicas and uses this ordering only for
/// retries after a refusal.
///
/// # Errors
///
/// Returns [`ClusterError::NoHealthyNode`] when no healthy node hosts the required models.
pub fn route_work(
    state: &ClusterState,
    plan: Option<&PlacementPlan>,
    now_ms: u64,
    request_id: &str,
    kind: WorkKind,
    required_models: &[ModelKey],
) -> Result<RouteChoice, ClusterError> {
    let mut candidates: Vec<(NodeId, u32, [u8; 32])> = state
        .healthy_nodes(now_ms)
        .into_iter()
        .filter(|advertisement| hosts(&advertisement.id, plan, required_models))
        .map(|advertisement| {
            (
                advertisement.id.clone(),
                free_slots_for(advertisement, kind, required_models),
                route_score(request_id, kind, &advertisement.id),
            )
        })
        .collect();
    if candidates.is_empty() {
        return Err(ClusterError::NoHealthyNode(request_id.to_owned()));
    }
    candidates.sort_by(|left, right| right.2.cmp(&left.2).then_with(|| left.0.cmp(&right.0)));
    let chosen = if candidates.len() >= 2 && candidates[1].1 > candidates[0].1 {
        1
    } else {
        0
    };
    let node = candidates[chosen].0.clone();
    let free_slots = candidates[chosen].1;
    let mut ordered = Vec::with_capacity(candidates.len());
    ordered.push(node.clone());
    ordered.extend(
        candidates
            .into_iter()
            .map(|(id, _, _)| id)
            .filter(|id| *id != node),
    );
    Ok(RouteChoice {
        node,
        free_slots,
        ordered,
    })
}

/// Attempts candidates in route order, retrying another node on [`ClusterError::NodeFull`].
///
/// This stateless helper does not update per-node refused-work metrics; production
/// paths that own a cluster handle record refusals through `SessionRouter` and
/// `RemoteClient` when their receivers return `NodeFull`.
///
/// # Errors
///
/// Returns [`ClusterError::NoHealthyNode`] when no candidate is suitable,
/// [`ClusterError::AllNodesFull`] when every candidate refused, or any other error
/// returned by `try_node`.
pub fn route_and_try<T, F>(
    state: &ClusterState,
    plan: Option<&PlacementPlan>,
    now_ms: u64,
    request_id: &str,
    kind: WorkKind,
    required_models: &[ModelKey],
    mut try_node: F,
) -> Result<(NodeId, T), ClusterError>
where
    F: FnMut(&NodeId) -> Result<T, ClusterError>,
{
    let choice = route_work(state, plan, now_ms, request_id, kind, required_models)?;
    for node in &choice.ordered {
        match try_node(node) {
            Ok(value) => return Ok((node.clone(), value)),
            Err(ClusterError::NodeFull(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Err(ClusterError::AllNodesFull(request_id.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use crate::capacity::WorkKind;
    use crate::error::ClusterError;
    use crate::id::{ModelKey, NodeId};
    use crate::placement::{Placement, PlacementPlan};
    use crate::state::{
        AdmissionPolicy, ClusterEnvelope, ClusterMessage, ClusterState, Hardware,
        NodeAdvertisement, NodeLoad,
    };

    fn key(byte: u8) -> iroh::SecretKey {
        iroh::SecretKey::from_bytes(&[byte; 32])
    }

    fn node_id(byte: u8) -> NodeId {
        NodeId::from_endpoint_id(key(byte).public())
    }

    fn ad(byte: u8) -> NodeAdvertisement {
        NodeAdvertisement {
            id: node_id(byte),
            hardware: Hardware {
                cpu_cores: 4,
                memory_mb: 4_096,
                gpus: Vec::new(),
            },
            loaded_models: Default::default(),
            load: NodeLoad::default(),
            desired_models: BTreeMap::new(),
            draining: false,
            free_slots: BTreeMap::new(),
            zone: None,
        }
    }

    fn two_node_state() -> (ClusterState, iroh::SecretKey) {
        let mut state = ClusterState::new(
            ad(1),
            AdmissionPolicy::new([node_id(2)], None).unwrap(),
            1_000,
        )
        .unwrap();
        let second = key(2);
        let joined =
            ClusterEnvelope::seal(&second, 1, 1, ClusterMessage::Advertisement(ad(2)), None)
                .unwrap();
        state.receive(joined, 100).unwrap();
        (state, second)
    }

    fn set_slots(
        state: &mut ClusterState,
        second: &iroh::SecretKey,
        byte: u8,
        generation: u64,
        slots: &[(ModelKey, WorkKind, u32)],
    ) {
        let mut map: BTreeMap<ModelKey, BTreeMap<WorkKind, u32>> = BTreeMap::new();
        for (model, kind, free) in slots {
            map.entry(model.clone()).or_default().insert(*kind, *free);
        }
        if byte == 1 {
            state.update_local(|local| local.free_slots = map);
        } else {
            let mut peer = ad(byte);
            peer.free_slots = map;
            let envelope = ClusterEnvelope::seal(
                second,
                1,
                generation,
                ClusterMessage::Advertisement(peer),
                None,
            )
            .unwrap();
            state.receive(envelope, 110).unwrap();
        }
    }

    fn plan_for(model: &ModelKey, nodes: Vec<NodeId>) -> PlacementPlan {
        PlacementPlan {
            placements: BTreeMap::from([(model.clone(), Placement::new(nodes))]),
        }
    }

    #[test]
    fn two_candidate_route_picks_higher_free_slots() {
        let (mut state, second) = two_node_state();
        let model = ModelKey::new("asr", "1");
        set_slots(
            &mut state,
            &second,
            1,
            2,
            &[(model.clone(), WorkKind::Live, 5)],
        );
        set_slots(
            &mut state,
            &second,
            2,
            2,
            &[(model.clone(), WorkKind::Live, 1)],
        );
        let plan = plan_for(&model, vec![node_id(1), node_id(2)]);
        let choice = route_work(
            &state,
            Some(&plan),
            120,
            "request-1",
            WorkKind::Live,
            std::slice::from_ref(&model),
        )
        .unwrap();
        assert_eq!(choice.node, node_id(1));
        assert_eq!(choice.free_slots, 5);
        let mut ordered = choice.ordered.clone();
        ordered.sort();
        let mut expected = vec![node_id(1), node_id(2)];
        expected.sort();
        assert_eq!(ordered, expected);

        set_slots(
            &mut state,
            &second,
            1,
            3,
            &[(model.clone(), WorkKind::Live, 0)],
        );
        set_slots(
            &mut state,
            &second,
            2,
            3,
            &[(model.clone(), WorkKind::Live, 9)],
        );
        let choice = route_work(
            &state,
            Some(&plan),
            130,
            "request-2",
            WorkKind::Live,
            std::slice::from_ref(&model),
        )
        .unwrap();
        assert_eq!(choice.node, node_id(2));
        assert_eq!(choice.free_slots, 9);
    }

    #[test]
    fn route_only_considers_healthy_assigned_hosts() {
        let (mut state, _) = two_node_state();
        let model = ModelKey::new("asr", "1");
        let plan = plan_for(&model, vec![node_id(1)]);
        let choice = route_work(
            &state,
            Some(&plan),
            120,
            "request-1",
            WorkKind::Recording,
            std::slice::from_ref(&model),
        )
        .unwrap();
        assert_eq!(choice.node, node_id(1));
        assert_eq!(choice.ordered, vec![node_id(1)]);

        state.update_local(|local| local.draining = true);
        assert!(
            route_work(
                &state,
                Some(&plan),
                130,
                "request-1",
                WorkKind::Recording,
                std::slice::from_ref(&model),
            )
            .is_err()
        );
    }

    #[test]
    fn route_and_try_retries_when_receiver_is_full() {
        let (mut state, second) = two_node_state();
        let model = ModelKey::new("asr", "1");
        set_slots(
            &mut state,
            &second,
            1,
            2,
            &[(model.clone(), WorkKind::Live, 5)],
        );
        set_slots(
            &mut state,
            &second,
            2,
            2,
            &[(model.clone(), WorkKind::Live, 1)],
        );
        let plan = plan_for(&model, vec![node_id(1), node_id(2)]);
        let mut attempts = Vec::new();
        let (node, value) = route_and_try(
            &state,
            Some(&plan),
            120,
            "request-1",
            WorkKind::Live,
            std::slice::from_ref(&model),
            |candidate| {
                attempts.push(candidate.clone());
                if *candidate == node_id(1) {
                    Err(ClusterError::NodeFull(candidate.clone()))
                } else {
                    Ok(42)
                }
            },
        )
        .unwrap();
        assert_eq!(node, node_id(2));
        assert_eq!(value, 42);
        assert_eq!(attempts, vec![node_id(1), node_id(2)]);

        let error = route_and_try(
            &state,
            Some(&plan),
            120,
            "request-2",
            WorkKind::Live,
            std::slice::from_ref(&model),
            |candidate| Err::<(), _>(ClusterError::NodeFull(candidate.clone())),
        )
        .unwrap_err();
        assert!(matches!(error, ClusterError::AllNodesFull(_)));
    }
}
