//! Session affinity: pin a live session to one healthy node with defined failover.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::ClusterError;
use crate::id::{ModelKey, NodeId};
use crate::placement::{Placement, PlacementPlan};
use crate::state::ClusterState;

/// Current node assignment for one session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRoute {
    /// Durable session identifier.
    pub session_id: String,
    /// Ordered candidate nodes, active node first.
    pub placement: Placement,
    /// Whether this route moved away from an unhealthy prior assignment.
    pub recovered: bool,
    /// Previous active node when recovery occurred.
    #[serde(default)]
    pub previous: Option<NodeId>,
}

impl SessionRoute {
    /// Returns the node currently serving the session.
    #[must_use]
    pub fn primary(&self) -> Option<&NodeId> {
        self.placement.primary()
    }
}

/// Tracks sticky session placements and fails over when a node becomes unhealthy.
#[derive(Debug, Default)]
pub struct SessionRouter {
    routes: BTreeMap<String, Placement>,
}

impl SessionRouter {
    /// Creates an empty session router.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the last recorded route for a session without evaluating health.
    #[must_use]
    pub fn recorded(&self, session_id: &str) -> Option<&Placement> {
        self.routes.get(session_id)
    }

    /// Routes a session to a healthy eligible node while keeping a healthy pin stable.
    ///
    /// A healthy existing primary stays selected. If it is gone, draining, or lacks the
    /// required model placement, the next healthy recorded candidate is used, or a fresh
    /// deterministic rendezvous placement is chosen. In-flight session state is not
    /// transferred over the mesh: callers rebuild connection-local state from Postgres
    /// and acknowledged input, while durable work remains queued in Postgres.
    pub fn route(
        &mut self,
        state: &ClusterState,
        plan: Option<&PlacementPlan>,
        now_ms: u64,
        session_id: &str,
        required_models: &[ModelKey],
    ) -> Result<SessionRoute, ClusterError> {
        let healthy: Vec<NodeId> = state
            .healthy_nodes(now_ms)
            .into_iter()
            .map(|advertisement| advertisement.id.clone())
            .collect();
        let candidates: Vec<NodeId> = healthy
            .into_iter()
            .filter(|node| can_host(node, plan, required_models))
            .collect();
        if candidates.is_empty() {
            return Err(ClusterError::NoHealthyNode(session_id.to_owned()));
        }

        if let Some(previous) = self.routes.get(session_id).cloned() {
            let previous_primary = previous.primary().cloned();
            let primary_healthy = previous_primary
                .as_ref()
                .is_some_and(|primary| candidates.contains(primary));
            let mut ordered: Vec<NodeId> = previous
                .nodes
                .iter()
                .filter(|node| candidates.contains(node))
                .cloned()
                .collect();
            for candidate in &candidates {
                if !ordered.contains(candidate) {
                    ordered.push(candidate.clone());
                }
            }
            let placement = Placement::new(ordered);
            self.routes.insert(session_id.to_owned(), placement.clone());
            return Ok(SessionRoute {
                session_id: session_id.to_owned(),
                placement,
                recovered: !primary_healthy,
                previous: if primary_healthy {
                    None
                } else {
                    previous_primary
                },
            });
        }

        let mut ordered = candidates;
        ordered.sort_by(|left, right| {
            primary_score(plan, required_models, right)
                .cmp(&primary_score(plan, required_models, left))
                .then_with(|| {
                    rendezvous_score(session_id, right).cmp(&rendezvous_score(session_id, left))
                })
                .then_with(|| left.cmp(right))
        });
        let placement = Placement::new(ordered);
        self.routes.insert(session_id.to_owned(), placement.clone());
        Ok(SessionRoute {
            session_id: session_id.to_owned(),
            placement,
            recovered: false,
            previous: None,
        })
    }
}

fn can_host(node: &NodeId, plan: Option<&PlacementPlan>, required_models: &[ModelKey]) -> bool {
    let Some(plan) = plan else {
        return required_models.is_empty();
    };
    // Nodes load only the models assigned to them as primary; other entries in
    // Placement::nodes are hardware-eligible fallbacks, not loaded replicas.
    required_models
        .iter()
        .all(|model| plan.primary(model) == Some(node))
}

fn primary_score(plan: Option<&PlacementPlan>, models: &[ModelKey], node: &NodeId) -> usize {
    let Some(plan) = plan else {
        return 0;
    };
    models
        .iter()
        .filter(|model| plan.primary(model) == Some(node))
        .count()
}

fn rendezvous_score(session_id: &str, node: &NodeId) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"sap-session-affinity-v1\0");
    hasher.update(session_id.as_bytes());
    hasher.update([0]);
    hasher.update(node.as_str().as_bytes());
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::placement::compute_placement;
    use crate::state::{
        AdmissionPolicy, ClusterEnvelope, ClusterMessage, Hardware, ModelPolicy, ModelRequirements,
        NodeAdvertisement, NodeLoad,
    };
    use iroh::SecretKey;

    fn key(byte: u8) -> SecretKey {
        SecretKey::from_bytes(&[byte; 32])
    }

    fn node_id(byte: u8) -> NodeId {
        NodeId::from_endpoint_id(key(byte).public())
    }

    fn ad(id: NodeId) -> NodeAdvertisement {
        NodeAdvertisement {
            id,
            hardware: Hardware {
                cpu_cores: 4,
                memory_mb: 4_096,
                gpus: Vec::new(),
            },
            loaded_models: Default::default(),
            load: NodeLoad::default(),
            desired_models: Default::default(),
            draining: false,
            free_slots: Default::default(),
            zone: None,
        }
    }

    fn two_node_state() -> (ClusterState, SecretKey) {
        let mut state = ClusterState::new(
            ad(node_id(1)),
            AdmissionPolicy::new([node_id(2)], None).unwrap(),
            1_000,
        )
        .unwrap();
        let second = key(2);
        let joined = ClusterEnvelope::seal(
            &second,
            1,
            1,
            ClusterMessage::Advertisement(ad(node_id(2))),
            None,
        )
        .unwrap();
        state.receive(joined, 100).unwrap();
        (state, second)
    }

    #[test]
    fn session_stays_pinned_while_primary_is_healthy_then_recovers() {
        let (mut state, second) = two_node_state();
        let mut router = SessionRouter::new();
        let first = router.route(&state, None, 100, "session-1", &[]).unwrap();
        assert!(!first.recovered);
        let primary = first.primary().unwrap().clone();
        for tick in [200, 300] {
            let again = router.route(&state, None, tick, "session-1", &[]).unwrap();
            assert_eq!(again.primary(), Some(&primary));
            assert!(!again.recovered);
        }

        if primary == node_id(1) {
            state.update_local(|local| local.draining = true);
        } else {
            let leave =
                ClusterEnvelope::seal(&second, 1, 2, ClusterMessage::Leave { reason: None }, None)
                    .unwrap();
            state.receive(leave, 400).unwrap();
        }
        let recovered = router.route(&state, None, 400, "session-1", &[]).unwrap();
        assert!(recovered.recovered);
        assert_eq!(recovered.previous.as_ref(), Some(&primary));
        assert_ne!(recovered.primary(), Some(&primary));
        if primary == node_id(1) {
            state.update_local(|local| local.draining = false);
        }
        let sticky = router.route(&state, None, 500, "session-1", &[]).unwrap();
        assert_eq!(sticky.primary(), recovered.primary());
        assert!(!sticky.recovered);
    }

    #[test]
    fn failover_is_deterministic_and_never_picks_unhealthy_nodes() {
        let (mut state, second) = two_node_state();
        let mut router = SessionRouter::new();
        let route_a = router
            .route(&state, None, 100, "same-session", &[])
            .unwrap();
        let mut other_router = SessionRouter::new();
        let route_b = other_router
            .route(&state, None, 100, "same-session", &[])
            .unwrap();
        assert_eq!(route_a.primary(), route_b.primary());

        // Drain node 2, then mark node 1 unhealthy by expiring after timeout; no node left.
        let mut draining = ad(node_id(2));
        draining.draining = true;
        let drain_update =
            ClusterEnvelope::seal(&second, 1, 2, ClusterMessage::Advertisement(draining), None)
                .unwrap();
        state.receive(drain_update, 200).unwrap();
        // Local node still healthy, so routing remains available locally.
        let route = router
            .route(&state, None, 200, "same-session", &[])
            .unwrap();
        assert_eq!(route.primary(), Some(&node_id(1)));

        state.update_local(|local| local.draining = true);
        let error = router
            .route(&state, None, 300, "same-session", &[])
            .unwrap_err();
        assert!(matches!(error, ClusterError::NoHealthyNode(_)));
        // The durable session id still exists and routes again when a node is healthy.
        state.update_local(|local| local.draining = false);
        let resumed = router
            .route(&state, None, 400, "same-session", &[])
            .unwrap();
        assert_eq!(resumed.primary(), Some(&node_id(1)));
    }

    #[test]
    fn required_model_candidates_follow_placement() {
        let (state, _) = two_node_state();
        let model = ModelKey::new("asr", "1");
        let mut plan = PlacementPlan::default();
        plan.placements
            .insert(model.clone(), Placement::new(vec![node_id(2), node_id(1)]));
        let mut router = SessionRouter::new();
        let route = router
            .route(
                &state,
                Some(&plan),
                100,
                "session-model",
                std::slice::from_ref(&model),
            )
            .unwrap();
        assert_eq!(route.primary(), Some(&node_id(2)));

        let missing = ModelKey::new("missing", "1");
        let error = router
            .route(&state, Some(&plan), 200, "session-model", &[missing])
            .unwrap_err();
        assert!(matches!(error, ClusterError::NoHealthyNode(_)));
    }

    #[test]
    fn two_model_session_routes_to_colocated_primary() {
        let (state, _) = two_node_state();
        let asr = ModelKey::new("asr", "1");
        let tts = ModelKey::new("tts", "1");
        let requests = BTreeMap::from([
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
        let plan = compute_placement(&state, 100, &requests);
        let owner = plan.primary(&asr).unwrap().clone();
        assert_eq!(plan.primary(&tts), Some(&owner));
        let mut router = SessionRouter::new();
        let route = router
            .route(&state, Some(&plan), 100, "two-model-session", &[asr, tts])
            .unwrap();
        assert_eq!(route.primary(), Some(&owner));
    }

    #[test]
    fn session_never_routes_to_non_primary_model_fallbacks() {
        let (mut state, second) = two_node_state();
        let model = ModelKey::new("asr", "1");
        let mut plan = PlacementPlan::default();
        plan.placements
            .insert(model.clone(), Placement::new(vec![node_id(2), node_id(1)]));
        let mut router = SessionRouter::new();
        let route = router
            .route(
                &state,
                Some(&plan),
                100,
                "fallback-session",
                std::slice::from_ref(&model),
            )
            .unwrap();
        assert_eq!(route.primary(), Some(&node_id(2)));

        let mut draining = ad(node_id(2));
        draining.draining = true;
        let drain =
            ClusterEnvelope::seal(&second, 1, 2, ClusterMessage::Advertisement(draining), None)
                .unwrap();
        state.receive(drain, 200).unwrap();
        let error = router
            .route(
                &state,
                Some(&plan),
                200,
                "fallback-session",
                std::slice::from_ref(&model),
            )
            .unwrap_err();
        assert!(
            matches!(error, ClusterError::NoHealthyNode(_)),
            "fallback node without the model must not receive the session"
        );

        // Splitting required models across nodes also leaves no single host.
        let (state, _) = two_node_state();
        let other = ModelKey::new("tts", "1");
        let mut split = PlacementPlan::default();
        split
            .placements
            .insert(model.clone(), Placement::new(vec![node_id(2), node_id(1)]));
        split
            .placements
            .insert(other.clone(), Placement::new(vec![node_id(1), node_id(2)]));
        let mut router = SessionRouter::new();
        let error = router
            .route(&state, Some(&split), 100, "split-session", &[model, other])
            .unwrap_err();
        assert!(matches!(error, ClusterError::NoHealthyNode(_)));
    }

    #[test]
    fn healthy_primary_refreshes_stale_fallback_candidates() {
        let (mut state, second) = two_node_state();
        let mut router = SessionRouter::new();
        let first = router
            .route(&state, None, 100, "refresh-session", &[])
            .unwrap();
        assert_eq!(first.placement.nodes.len(), 2);
        let primary = first.primary().unwrap().clone();

        if primary == node_id(1) {
            let mut draining = ad(node_id(2));
            draining.draining = true;
            let drain =
                ClusterEnvelope::seal(&second, 1, 2, ClusterMessage::Advertisement(draining), None)
                    .unwrap();
            state.receive(drain, 200).unwrap();
        } else {
            state.update_local(|local| local.draining = true);
        }
        let refreshed = router
            .route(&state, None, 200, "refresh-session", &[])
            .unwrap();
        assert_eq!(refreshed.placement.nodes, vec![primary]);
        assert!(!refreshed.recovered);
    }
}
