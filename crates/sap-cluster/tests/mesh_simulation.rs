use std::collections::{BTreeMap, BTreeSet};

use iroh::SecretKey;
use sap_cluster::{
    AdmissionPolicy, CapacityLease, CapacityTracker, ClusterEnvelope, ClusterError, ClusterMessage,
    ClusterState, FreeCapacity, Hardware, ModelKey, ModelPolicy, ModelRequirements,
    NodeAdvertisement, NodeId, NodeLoad, PlacementPlan, SessionRouter, WorkKind, compute_placement,
    rebalance_for_local, route_and_try, route_work,
};

const SECRET: &[u8] = b"mesh-sim-secret";
const PEER_TIMEOUT_MS: u64 = 1_000_000;

fn key(byte: u8) -> SecretKey {
    SecretKey::from_bytes(&[byte; 32])
}

fn id(byte: u8) -> NodeId {
    NodeId::from_endpoint_id(key(byte).public())
}

fn model(name: &str) -> ModelKey {
    ModelKey::new(name, "1")
}

fn requirements(policy: ModelPolicy) -> ModelRequirements {
    ModelRequirements {
        memory_mb: 256,
        gpu_memory_mb: 0,
        policy,
    }
}

fn slot_map(model: &ModelKey, kind: WorkKind, free: u32) -> FreeCapacity {
    BTreeMap::from([(model.clone(), BTreeMap::from([(kind, free)]))])
}

fn base_ad(byte: u8) -> NodeAdvertisement {
    NodeAdvertisement {
        id: id(byte),
        hardware: Hardware {
            cpu_cores: 8,
            memory_mb: 4_096,
            gpus: Vec::new(),
        },
        loaded_models: BTreeSet::new(),
        load: NodeLoad::default(),
        desired_models: BTreeMap::new(),
        draining: false,
        free_slots: BTreeMap::new(),
        zone: None,
    }
}

struct Mesh {
    view: ClusterState,
    keys: BTreeMap<NodeId, SecretKey>,
    ads: BTreeMap<NodeId, NodeAdvertisement>,
    generations: BTreeMap<NodeId, u64>,
    now: u64,
}

impl Mesh {
    fn new(nodes: Vec<(u8, NodeAdvertisement)>) -> Self {
        assert!(!nodes.is_empty());
        let (first_byte, first_ad) = nodes[0].clone();
        let mut keys = BTreeMap::new();
        let mut ads = BTreeMap::new();
        let mut generations = BTreeMap::new();
        keys.insert(first_ad.id.clone(), key(first_byte));
        ads.insert(first_ad.id.clone(), first_ad.clone());
        generations.insert(first_ad.id.clone(), 1);
        let mut view = ClusterState::new(
            first_ad,
            AdmissionPolicy::new(Vec::new(), Some("mesh-sim-secret".into())).unwrap(),
            PEER_TIMEOUT_MS,
        )
        .unwrap();
        for (byte, mut advertisement) in nodes.into_iter().skip(1) {
            let node_key = key(byte);
            advertisement.id = NodeId::from_endpoint_id(node_key.public());
            assert_eq!(advertisement.id, id(byte));
            keys.insert(advertisement.id.clone(), node_key.clone());
            ads.insert(advertisement.id.clone(), advertisement.clone());
            generations.insert(advertisement.id.clone(), 1);
            let envelope = ClusterEnvelope::seal(
                &node_key,
                1,
                1,
                ClusterMessage::Advertisement(advertisement),
                Some(SECRET),
            )
            .unwrap();
            view.receive(envelope, 100).unwrap();
        }
        Self {
            view,
            keys,
            ads,
            generations,
            now: 200,
        }
    }

    fn now(&self) -> u64 {
        self.now
    }

    fn update(&mut self, node: &NodeId, update: impl FnOnce(&mut NodeAdvertisement)) {
        let mut advertisement = self.ads.get(node).unwrap().clone();
        update(&mut advertisement);
        if node == self.view.local_node() {
            self.view
                .update_local(|local| *local = advertisement.clone());
        } else {
            let node_key = self.keys.get(node).unwrap().clone();
            let generation = {
                let generation = self.generations.get_mut(node).unwrap();
                *generation += 1;
                *generation
            };
            self.now += 10;
            let envelope = ClusterEnvelope::seal(
                &node_key,
                1,
                generation,
                ClusterMessage::Advertisement(advertisement.clone()),
                Some(SECRET),
            )
            .unwrap();
            self.view.receive(envelope, self.now).unwrap();
        }
        self.ads.insert(node.clone(), advertisement);
    }

    fn add_node(&mut self, byte: u8, mut advertisement: NodeAdvertisement) {
        let node_key = key(byte);
        advertisement.id = NodeId::from_endpoint_id(node_key.public());
        let node_id = advertisement.id.clone();
        self.keys.insert(node_id.clone(), node_key.clone());
        self.ads.insert(node_id.clone(), advertisement.clone());
        self.generations.insert(node_id, 1);
        self.now += 10;
        let envelope = ClusterEnvelope::seal(
            &node_key,
            1,
            1,
            ClusterMessage::Advertisement(advertisement),
            Some(SECRET),
        )
        .unwrap();
        self.view.receive(envelope, self.now).unwrap();
    }

    fn leave(&mut self, node: &NodeId) {
        let node_key = self.keys.get(node).unwrap().clone();
        let generation = {
            let generation = self.generations.get_mut(node).unwrap();
            *generation += 1;
            *generation
        };
        self.now += 10;
        let envelope = ClusterEnvelope::seal(
            &node_key,
            1,
            generation,
            ClusterMessage::Leave { reason: None },
            Some(SECRET),
        )
        .unwrap();
        self.view.receive(envelope, self.now).unwrap();
    }

    fn requests(&self) -> BTreeMap<ModelKey, ModelRequirements> {
        self.view.desired_models(self.now)
    }

    fn plan(&self, _model: &ModelKey) -> PlacementPlan {
        compute_placement(&self.view, self.now, &self.requests())
    }
}

fn pipeline_node(
    byte: u8,
    zone: Option<&str>,
    model: &ModelKey,
    policy: ModelPolicy,
) -> (u8, NodeAdvertisement) {
    let mut advertisement = base_ad(byte);
    advertisement.zone = zone.map(str::to_owned);
    advertisement
        .desired_models
        .insert(model.clone(), requirements(policy));
    (byte, advertisement)
}

#[test]
fn full_node_refuses_work_and_sender_retries_another_node() {
    let live = model("asr");
    let policy = ModelPolicy::fixed(2);
    let mut first = base_ad(1);
    first.zone = Some("zone-a".into());
    first
        .desired_models
        .insert(live.clone(), requirements(policy));
    first.free_slots = slot_map(&live, WorkKind::Live, 5);
    let mut second = base_ad(2);
    second.zone = Some("zone-b".into());
    second
        .desired_models
        .insert(live.clone(), requirements(policy));
    second.free_slots = slot_map(&live, WorkKind::Live, 1);
    let mut mesh = Mesh::new(vec![(1, first), (2, second)]);
    let now = mesh.now();
    let plan = mesh.plan(&live);
    assert_eq!(plan.placement(&live).unwrap().nodes.len(), 2);

    // Stale advertisements say node 1 has more slots, but its receiver is actually full.
    let mut trackers = BTreeMap::new();
    trackers.insert(
        id(1),
        std::sync::Arc::new(CapacityTracker::new(FreeCapacity::new())),
    );
    trackers.insert(
        id(2),
        std::sync::Arc::new(CapacityTracker::new(slot_map(&live, WorkKind::Live, 2))),
    );
    let mut attempts = Vec::new();
    let (accepted, lease): (NodeId, CapacityLease) = route_and_try(
        &mesh.view,
        Some(&plan),
        now,
        "request-full",
        WorkKind::Live,
        std::slice::from_ref(&live),
        |node| {
            attempts.push(node.clone());
            trackers[node]
                .try_acquire(WorkKind::Live, std::slice::from_ref(&live))
                .map_err(|_| ClusterError::NodeFull(node.clone()))
        },
    )
    .unwrap();
    assert_eq!(attempts, vec![id(1), id(2)]);
    assert_eq!(accepted, id(2));
    assert_eq!(trackers[&id(2)].free_slots()[&live][&WorkKind::Live], 1);
    drop(lease);
    assert_eq!(trackers[&id(2)].free_slots()[&live][&WorkKind::Live], 2);

    // Draining every suitable node leaves no candidate; keeping both full exhausts retries.
    let choice = route_work(
        &mesh.view,
        Some(&plan),
        now,
        "request-full",
        WorkKind::Live,
        std::slice::from_ref(&live),
    )
    .unwrap();
    assert_eq!(choice.node, id(1));
    let error = route_and_try(
        &mesh.view,
        Some(&plan),
        now,
        "request-all-full",
        WorkKind::Live,
        std::slice::from_ref(&live),
        |node| Err::<(), _>(ClusterError::NodeFull(node.clone())),
    )
    .unwrap_err();
    assert!(matches!(error, ClusterError::AllNodesFull(_)));

    mesh.update(&id(1), |ad| ad.draining = true);
    mesh.update(&id(2), |ad| ad.draining = true);
    let drained = compute_placement(&mesh.view, mesh.now(), &mesh.requests());
    assert!(drained.desired_for(&id(1)).is_empty());
    assert!(drained.desired_for(&id(2)).is_empty());
}

#[test]
fn replicas_spread_across_zones_and_stay_put_across_load_and_joins() {
    let live = model("asr");
    let policy = ModelPolicy::fixed(3);
    let nodes: Vec<_> = (1..=6)
        .map(|byte| {
            let zone = match (byte - 1) / 2 {
                0 => "zone-a",
                1 => "zone-b",
                _ => "zone-c",
            };
            pipeline_node(byte, Some(zone), &live, policy)
        })
        .collect();
    let mut mesh = Mesh::new(nodes);
    let plan = mesh.plan(&live);
    let replicas = plan.placement(&live).unwrap().nodes.clone();
    assert_eq!(replicas.len(), 3);
    let zones: BTreeSet<_> = replicas
        .iter()
        .map(|node| mesh.ads[node].zone.clone().unwrap())
        .collect();
    assert_eq!(zones.len(), 3, "replicas must occupy distinct zones");

    for node in &replicas {
        mesh.update(node, |ad| {
            ad.loaded_models.insert(live.clone());
        });
    }
    mesh.update(&id(1), |ad| {
        ad.load = NodeLoad {
            active_requests: 10_000,
            queued_requests: 500,
        };
    });
    let stable = mesh.plan(&live);
    assert_eq!(stable, plan, "load changes must not move replicas");
    assert!(
        rebalance_for_local(&mesh.view, &stable, mesh.now())
            .unload
            .is_empty()
    );

    let (byte, mut newcomer) = pipeline_node(7, Some("zone-d"), &live, policy);
    newcomer.id = id(byte);
    mesh.add_node(byte, newcomer);
    let after_join = mesh.plan(&live);
    assert_eq!(
        after_join.placement(&live).unwrap().nodes,
        replicas,
        "joining node must not move already loaded replicas"
    );
}

#[test]
fn all_capable_policy_places_copies_only_on_capable_nodes() {
    let live = model("asr");
    let policy = ModelPolicy::all_capable();
    let mut nodes: Vec<_> = (1..=5)
        .map(|byte| pipeline_node(byte, None, &live, policy))
        .collect();
    nodes[2].1.hardware.memory_mb = 64;
    let mesh = Mesh::new(nodes);
    let plan = mesh.plan(&live);
    let replicas = plan.placement(&live).unwrap().nodes.clone();
    assert_eq!(replicas.len(), 4);
    assert!(!replicas.contains(&id(3)));
    assert!(plan.desired_for(&id(3)).is_empty());
}

#[test]
fn drain_and_leave_replace_replicas_and_live_sessions_fail_over() {
    let live = model("asr");
    let policy = ModelPolicy::fixed(2);
    let mut nodes = vec![(1, base_ad(1))];
    nodes.extend((2..=5).map(|byte| pipeline_node(byte, None, &live, policy)));
    let mut mesh = Mesh::new(nodes);
    let initial = mesh.plan(&live);
    let initial_replicas = initial.placement(&live).unwrap().nodes.clone();
    assert_eq!(initial_replicas.len(), 2);
    for node in &initial_replicas {
        mesh.update(node, |ad| {
            ad.loaded_models.insert(live.clone());
            ad.free_slots = slot_map(&live, WorkKind::Live, 3);
        });
    }
    let now = mesh.now();
    let plan = mesh.plan(&live);
    let mut router = SessionRouter::new();
    let route = router
        .route(
            &mesh.view,
            Some(&plan),
            now,
            "live-1",
            std::slice::from_ref(&live),
        )
        .unwrap();
    let pinned = route.primary().unwrap().clone();
    assert!(initial_replicas.contains(&pinned));

    // Load changes never move a live session.
    mesh.update(&pinned, |ad| {
        ad.load = NodeLoad {
            active_requests: 500,
            queued_requests: 20,
        };
        ad.free_slots = slot_map(&live, WorkKind::Live, 0);
    });
    let still = router
        .route(
            &mesh.view,
            Some(&plan),
            mesh.now(),
            "live-1",
            std::slice::from_ref(&live),
        )
        .unwrap();
    assert_eq!(still.primary(), Some(&pinned));
    assert!(!still.recovered);

    // Draining the pinned node moves its replica and its live session.
    mesh.update(&pinned, |ad| ad.draining = true);
    let after_drain = mesh.plan(&live);
    let replicas = after_drain.placement(&live).unwrap().nodes.clone();
    assert_eq!(replicas.len(), 2);
    assert!(!replicas.contains(&pinned));
    assert!(mesh.ads[&pinned].loaded_models.contains(&live));
    let moved = router
        .route(
            &mesh.view,
            Some(&after_drain),
            mesh.now(),
            "live-1",
            std::slice::from_ref(&live),
        )
        .unwrap();
    assert!(moved.recovered);
    assert_eq!(moved.previous.as_ref(), Some(&pinned));
    let replacement = moved.primary().unwrap().clone();
    assert_ne!(replacement, pinned);

    // A peer leaving is also replaced and fails the pinned session over again.
    mesh.leave(&replacement);
    let after_leave = mesh.plan(&live);
    let replicas = after_leave.placement(&live).unwrap().nodes.clone();
    assert_eq!(replicas.len(), 2);
    assert!(!replicas.contains(&replacement));
    let failed_over = router
        .route(
            &mesh.view,
            Some(&after_leave),
            mesh.now(),
            "live-1",
            std::slice::from_ref(&live),
        )
        .unwrap();
    assert!(failed_over.recovered);
    assert_eq!(failed_over.previous.as_ref(), Some(&replacement));
}

#[test]
fn fit_loss_loads_replacement_before_unloading() {
    let live = model("asr");
    let mut local = base_ad(1);
    local.hardware.memory_mb = 64;
    local.loaded_models.insert(live.clone());
    let mut peer = base_ad(2);
    peer.desired_models
        .insert(live.clone(), requirements(ModelPolicy::default()));
    local
        .desired_models
        .insert(live.clone(), requirements(ModelPolicy::default()));
    let mut mesh = Mesh::new(vec![(1, local), (2, peer)]);
    let plan = mesh.plan(&live);
    assert_eq!(plan.placement(&live).unwrap().nodes, vec![id(2)]);
    let waiting = rebalance_for_local(&mesh.view, &plan, mesh.now());
    assert!(waiting.unload.is_empty());
    mesh.update(&id(2), |ad| {
        ad.loaded_models.insert(live.clone());
    });
    let ready = rebalance_for_local(&mesh.view, &plan, mesh.now());
    assert_eq!(ready.unload, vec![live]);
}

#[test]
fn hundred_node_scale_places_replicas_and_routes_sessions() {
    let live = model("asr");
    let policy = ModelPolicy::all_capable();
    let nodes: Vec<_> = (1..=100)
        .map(|byte| {
            let zone = format!("zone-{}", byte % 5);
            let (_, mut advertisement) = pipeline_node(byte, Some(&zone), &live, policy);
            advertisement.free_slots = slot_map(&live, WorkKind::Live, 4);
            (byte, advertisement)
        })
        .collect();
    let mut mesh = Mesh::new(nodes);
    let plan = mesh.plan(&live);
    let replicas = plan.placement(&live).unwrap().nodes.clone();
    assert_eq!(replicas.len(), 100);
    let zones: BTreeSet<_> = replicas
        .iter()
        .map(|node| mesh.ads[node].zone.clone().unwrap())
        .collect();
    assert_eq!(zones.len(), 5);

    let trackers: BTreeMap<NodeId, std::sync::Arc<CapacityTracker>> = (1..=100)
        .map(|byte| {
            (
                id(byte),
                std::sync::Arc::new(CapacityTracker::new(slot_map(&live, WorkKind::Live, 4))),
            )
        })
        .collect();
    let mut leases: Vec<CapacityLease> = Vec::new();
    let mut counts: BTreeMap<NodeId, usize> = BTreeMap::new();
    for index in 1..=300 {
        let now = mesh.now();
        let request_id = format!("scale-session-{index}");
        let (node, lease) = route_and_try(
            &mesh.view,
            Some(&plan),
            now,
            &request_id,
            WorkKind::Live,
            std::slice::from_ref(&live),
            |candidate| {
                trackers[candidate]
                    .try_acquire(WorkKind::Live, std::slice::from_ref(&live))
                    .map_err(|_| ClusterError::NodeFull(candidate.clone()))
            },
        )
        .unwrap();
        *counts.entry(node.clone()).or_default() += 1;
        let free = trackers[&node].free_slots();
        mesh.update(&node, |ad| ad.free_slots = free);
        leases.push(lease);
    }
    assert_eq!(leases.len(), 300);
    assert!(counts.values().all(|count| *count <= 4));
    assert!(
        counts.len() > 70,
        "two-choice routing should spread sessions across nodes, used {}",
        counts.len()
    );

    // Draining ten nodes removes exactly their replicas from the all-capable placement.
    for byte in 1..=10 {
        mesh.update(&id(byte), |ad| ad.draining = true);
    }
    let after_drain = mesh.plan(&live);
    let remaining = after_drain.placement(&live).unwrap().nodes.clone();
    assert_eq!(remaining.len(), 90);
    for byte in 1..=10 {
        assert!(!remaining.contains(&id(byte)));
    }

    drop(leases);
    for tracker in trackers.values() {
        let free = tracker.free_slots();
        assert_eq!(free[&live][&WorkKind::Live], 4);
    }
}
