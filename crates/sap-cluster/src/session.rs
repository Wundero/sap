//! Session affinity: pin a live session to one healthy node with defined failover.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::capacity::WorkKind;
use crate::error::ClusterError;
use crate::id::{ModelKey, NodeId};
use crate::metrics::MetricsTracker;
use crate::placement::{Placement, PlacementPlan};
use crate::routing::route_work;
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
    metrics: Option<Arc<MetricsTracker>>,
}

impl SessionRouter {
    /// Creates an empty session router.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a router that records capacity refusals for cluster metrics.
    #[must_use]
    pub(crate) fn with_metrics(metrics: Arc<MetricsTracker>) -> Self {
        Self {
            routes: BTreeMap::new(),
            metrics: Some(metrics),
        }
    }

    fn record_refusal(&self, models: &[ModelKey]) {
        if let Some(metrics) = &self.metrics {
            metrics.record_refusal(models);
        }
    }

    /// Returns the last recorded route for a session without evaluating health.
    #[must_use]
    pub fn recorded(&self, session_id: &str) -> Option<&Placement> {
        self.routes.get(session_id)
    }

    /// Routes a session to a healthy eligible node while keeping a healthy pin stable.
    ///
    /// New sessions pick their owner by rendezvous hashing `session_id` over the
    /// healthy placement replicas, so independent gateways agree even when advertised
    /// free slots differ. Free-slot ordering from routing is used only for retry order
    /// after a refused owner. A healthy existing primary stays selected because live
    /// sessions stay pinned until their node drains or fails. If the pinned node refuses
    /// new admission with [`ClusterError::NodeFull`], another suitable node is tried.
    /// In-flight session state is not transferred over the mesh: callers rebuild
    /// connection-local state from Postgres and acknowledged input, while durable work
    /// remains queued in Postgres.
    ///
    /// # Errors
    ///
    /// Returns [`ClusterError::NoHealthyNode`], [`ClusterError::AllNodesFull`], or an
    /// admission error returned by `try_accept`.
    pub fn route(
        &mut self,
        state: &ClusterState,
        plan: Option<&PlacementPlan>,
        now_ms: u64,
        session_id: &str,
        required_models: &[ModelKey],
    ) -> Result<SessionRoute, ClusterError> {
        self.route_trying(state, plan, now_ms, session_id, required_models, |_| Ok(()))
    }

    /// Routes a session, calling `try_accept` before pinning a node so a full node can
    /// refuse and the sender can try the next candidate.
    pub fn route_trying<F>(
        &mut self,
        state: &ClusterState,
        plan: Option<&PlacementPlan>,
        now_ms: u64,
        session_id: &str,
        required_models: &[ModelKey],
        mut try_accept: F,
    ) -> Result<SessionRoute, ClusterError>
    where
        F: FnMut(&NodeId) -> Result<(), ClusterError>,
    {
        let fresh = route_work(
            state,
            plan,
            now_ms,
            session_id,
            WorkKind::Live,
            required_models,
        )?;
        let ordered = session_order(session_id, &fresh.ordered);
        let previous = self.routes.get(session_id).cloned();
        let previous_primary = previous.as_ref().and_then(Placement::primary).cloned();

        if let Some(primary) = previous_primary.clone()
            && ordered.contains(&primary)
        {
            match try_accept(&primary) {
                Ok(()) => {
                    let placement = placement_starting(&primary, &ordered);
                    self.routes.insert(session_id.to_owned(), placement.clone());
                    return Ok(SessionRoute {
                        session_id: session_id.to_owned(),
                        placement,
                        recovered: false,
                        previous: None,
                    });
                }
                Err(ClusterError::NodeFull(_)) => {
                    self.record_refusal(required_models);
                    for candidate in ordered.iter().filter(|node| **node != primary) {
                        match try_accept(candidate) {
                            Ok(()) => {
                                let placement = placement_starting(candidate, &ordered);
                                self.routes.insert(session_id.to_owned(), placement.clone());
                                return Ok(SessionRoute {
                                    session_id: session_id.to_owned(),
                                    placement,
                                    recovered: true,
                                    previous: Some(primary),
                                });
                            }
                            Err(ClusterError::NodeFull(_)) => {
                                self.record_refusal(required_models);
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    return Err(ClusterError::AllNodesFull(session_id.to_owned()));
                }
                Err(error) => return Err(error),
            }
        }

        for candidate in &ordered {
            match try_accept(candidate) {
                Ok(()) => {
                    let placement = placement_starting(candidate, &ordered);
                    self.routes.insert(session_id.to_owned(), placement.clone());
                    let recovered = previous_primary
                        .as_ref()
                        .is_some_and(|previous| previous != candidate);
                    return Ok(SessionRoute {
                        session_id: session_id.to_owned(),
                        placement,
                        recovered,
                        previous: recovered.then_some(previous_primary.clone()).flatten(),
                    });
                }
                Err(ClusterError::NodeFull(_)) => {
                    self.record_refusal(required_models);
                }
                Err(error) => return Err(error),
            }
        }
        Err(ClusterError::AllNodesFull(session_id.to_owned()))
    }
}

fn placement_starting(primary: &NodeId, ordered: &[NodeId]) -> Placement {
    let mut nodes = Vec::with_capacity(ordered.len());
    nodes.push(primary.clone());
    nodes.extend(ordered.iter().filter(|node| *node != primary).cloned());
    Placement::new(nodes)
}

fn session_order(session_id: &str, retry_order: &[NodeId]) -> Vec<NodeId> {
    let Some(owner) = retry_order.iter().min_by(|left, right| {
        session_score(session_id, right)
            .cmp(&session_score(session_id, left))
            .then_with(|| left.cmp(right))
    }) else {
        return Vec::new();
    };
    placement_starting(owner, retry_order).nodes
}

fn session_score(session_id: &str, node: &NodeId) -> [u8; 32] {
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
            .insert(model.clone(), Placement::new(vec![node_id(2)]));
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
            .insert(model.clone(), Placement::new(vec![node_id(2)]));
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
            .insert(model.clone(), Placement::new(vec![node_id(2)]));
        split
            .placements
            .insert(other.clone(), Placement::new(vec![node_id(1)]));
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

    fn set_live_slots(
        state: &mut ClusterState,
        second: &SecretKey,
        generation: u64,
        local_slots: u32,
        peer_slots: u32,
        model: &ModelKey,
    ) {
        let map = |slots: u32| {
            BTreeMap::from([(
                model.clone(),
                BTreeMap::from([(crate::capacity::WorkKind::Live, slots)]),
            )])
        };
        state.update_local(|local| local.free_slots = map(local_slots));
        let mut peer = ad(node_id(2));
        peer.free_slots = map(peer_slots);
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

    #[test]
    fn live_session_owner_ignores_free_slots_and_stays_pinned_until_drain() {
        let (mut state, second) = two_node_state();
        let model = ModelKey::new("asr", "1");
        let mut plan = PlacementPlan::default();
        plan.placements
            .insert(model.clone(), Placement::new(vec![node_id(1), node_id(2)]));
        set_live_slots(&mut state, &second, 2, 5, 1, &model);
        let mut router = SessionRouter::new();
        let first = router
            .route(
                &state,
                Some(&plan),
                100,
                "live-session",
                std::slice::from_ref(&model),
            )
            .unwrap();
        let owner = first.primary().unwrap().clone();
        let other = if owner == node_id(1) {
            node_id(2)
        } else {
            node_id(1)
        };

        // Load/free-slot changes on both nodes must not move a pinned session or a
        // fresh gateway's deterministic owner.
        set_live_slots(&mut state, &second, 3, 0, 100, &model);
        state.update_local(|local| {
            local.load = NodeLoad {
                active_requests: 99,
                queued_requests: 1,
            };
        });
        let mut other_gateway = SessionRouter::new();
        let fresh = other_gateway
            .route(
                &state,
                Some(&plan),
                110,
                "live-session",
                std::slice::from_ref(&model),
            )
            .unwrap();
        assert_eq!(fresh.primary(), Some(&owner));
        let pinned = router
            .route(
                &state,
                Some(&plan),
                120,
                "live-session",
                std::slice::from_ref(&model),
            )
            .unwrap();
        assert_eq!(pinned.primary(), Some(&owner));
        assert!(!pinned.recovered);

        // Once the pinned node drains, the session fails over.
        if owner == node_id(1) {
            state.update_local(|local| local.draining = true);
        } else {
            let mut draining = ad(node_id(2));
            draining.draining = true;
            let envelope =
                ClusterEnvelope::seal(&second, 1, 4, ClusterMessage::Advertisement(draining), None)
                    .unwrap();
            state.receive(envelope, 130).unwrap();
        }
        let moved = router
            .route(
                &state,
                Some(&plan),
                140,
                "live-session",
                std::slice::from_ref(&model),
            )
            .unwrap();
        assert_eq!(moved.primary(), Some(&other));
        assert!(moved.recovered);
        assert_eq!(moved.previous.as_ref(), Some(&owner));
    }

    #[test]
    fn session_owner_is_deterministic_across_gateway_snapshots() {
        let model = ModelKey::new("asr", "1");
        let mut plan = PlacementPlan::default();
        plan.placements
            .insert(model.clone(), Placement::new(vec![node_id(1), node_id(2)]));

        let (mut gateway_a, second_a) = two_node_state();
        set_live_slots(&mut gateway_a, &second_a, 2, 5, 1, &model);
        let (mut gateway_b, second_b) = two_node_state();
        set_live_slots(&mut gateway_b, &second_b, 2, 1, 5, &model);

        let mut router_a = SessionRouter::new();
        let mut router_b = SessionRouter::new();
        let route_a = router_a
            .route(
                &gateway_a,
                Some(&plan),
                100,
                "same-session",
                std::slice::from_ref(&model),
            )
            .unwrap();
        let route_b = router_b
            .route(
                &gateway_b,
                Some(&plan),
                100,
                "same-session",
                std::slice::from_ref(&model),
            )
            .unwrap();
        assert_eq!(route_a.primary(), route_b.primary());
        assert!(route_a.primary() == Some(&node_id(1)) || route_a.primary() == Some(&node_id(2)));
    }

    #[test]
    fn route_trying_records_refused_work_metrics() {
        let (mut state, second) = two_node_state();
        let model = ModelKey::new("asr", "1");
        let mut plan = PlacementPlan::default();
        plan.placements
            .insert(model.clone(), Placement::new(vec![node_id(1), node_id(2)]));
        set_live_slots(&mut state, &second, 2, 5, 1, &model);
        let tracker = Arc::new(crate::metrics::MetricsTracker::default());
        let mut router = SessionRouter::with_metrics(tracker.clone());
        router
            .route_trying(
                &state,
                Some(&plan),
                100,
                "refusal-metrics",
                std::slice::from_ref(&model),
                |candidate| Err::<(), _>(ClusterError::NodeFull(candidate.clone())),
            )
            .unwrap_err();
        let metrics = tracker.snapshot(&state, &plan, 100);
        assert_eq!(metrics.models[&model].refused_work, 2);
    }

    #[test]
    fn route_trying_retries_refused_node_and_pins_accepted_node() {
        let (mut state, second) = two_node_state();
        let model = ModelKey::new("asr", "1");
        let mut plan = PlacementPlan::default();
        plan.placements
            .insert(model.clone(), Placement::new(vec![node_id(1), node_id(2)]));
        set_live_slots(&mut state, &second, 2, 5, 1, &model);
        let owner = SessionRouter::new()
            .route(
                &state,
                Some(&plan),
                100,
                "retry-session",
                std::slice::from_ref(&model),
            )
            .unwrap()
            .primary()
            .unwrap()
            .clone();
        let fallback = if owner == node_id(1) {
            node_id(2)
        } else {
            node_id(1)
        };
        let mut router = SessionRouter::new();
        let mut attempts = Vec::new();
        let route = router
            .route_trying(
                &state,
                Some(&plan),
                100,
                "retry-session",
                std::slice::from_ref(&model),
                |candidate| {
                    attempts.push(candidate.clone());
                    if *candidate == owner {
                        Err(ClusterError::NodeFull(candidate.clone()))
                    } else {
                        Ok(())
                    }
                },
            )
            .unwrap();
        assert_eq!(route.primary(), Some(&fallback));
        assert_eq!(attempts, vec![owner, fallback.clone()]);

        // Subsequent routing stays pinned to the accepted node.
        let sticky = router
            .route(
                &state,
                Some(&plan),
                120,
                "retry-session",
                std::slice::from_ref(&model),
            )
            .unwrap();
        assert_eq!(sticky.primary(), Some(&fallback));

        let error = router
            .route_trying(
                &state,
                Some(&plan),
                140,
                "all-full-session",
                std::slice::from_ref(&model),
                |candidate| Err::<(), _>(ClusterError::NodeFull(candidate.clone())),
            )
            .unwrap_err();
        assert!(matches!(error, ClusterError::AllNodesFull(_)));
    }
}
