use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use sap_cluster::{
    AdmissionPolicy, ClusterError, ClusterOptions, ClusterRelayMode, DiscoveryResolver,
    DnsDiscovery, Hardware, LocalUpdate, ModelHost, ModelKey, ModelPolicy, ModelRequirements,
    PeerDiscovery, ServiceTarget, StaticDiscovery, start_cluster,
};

struct RecordingHost {
    loaded: Arc<Mutex<BTreeSet<ModelKey>>>,
}

struct ExclusiveHost {
    loaded: Arc<Mutex<BTreeSet<ModelKey>>>,
    limit: usize,
}

#[async_trait]
impl ModelHost for ExclusiveHost {
    async fn load(&self, model: &ModelKey) -> Result<(), ClusterError> {
        let mut loaded = self.loaded.lock().unwrap();
        if loaded.len() >= self.limit {
            return Err(ClusterError::Runtime(
                "models cannot coexist in memory".into(),
            ));
        }
        loaded.insert(model.clone());
        Ok(())
    }

    async fn unload(&self, model: &ModelKey) -> Result<(), ClusterError> {
        self.loaded.lock().unwrap().remove(model);
        Ok(())
    }
}

struct PendingHost;

#[async_trait]
impl ModelHost for PendingHost {
    async fn load(&self, _model: &ModelKey) -> Result<(), ClusterError> {
        std::future::pending().await
    }

    async fn unload(&self, _model: &ModelKey) -> Result<(), ClusterError> {
        Ok(())
    }
}

struct GatedHost {
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    loaded: Arc<Mutex<BTreeSet<ModelKey>>>,
}

#[async_trait]
impl ModelHost for GatedHost {
    async fn load(&self, model: &ModelKey) -> Result<(), ClusterError> {
        self.started.notify_one();
        self.release.notified().await;
        self.loaded.lock().unwrap().insert(model.clone());
        Ok(())
    }

    async fn unload(&self, model: &ModelKey) -> Result<(), ClusterError> {
        self.loaded.lock().unwrap().remove(model);
        Ok(())
    }
}

#[async_trait]
impl ModelHost for RecordingHost {
    async fn load(&self, model: &ModelKey) -> Result<(), ClusterError> {
        self.loaded.lock().unwrap().insert(model.clone());
        Ok(())
    }

    async fn unload(&self, model: &ModelKey) -> Result<(), ClusterError> {
        self.loaded.lock().unwrap().remove(model);
        Ok(())
    }
}

fn options(
    secret: &str,
    seeds: Vec<String>,
    desired_models: BTreeMap<ModelKey, ModelRequirements>,
    host: Arc<dyn ModelHost>,
) -> ClusterOptions {
    let discovery: Arc<dyn PeerDiscovery> = Arc::new(StaticDiscovery::default());
    let mut options = ClusterOptions::new(
        "sap-local-test",
        AdmissionPolicy::new(Vec::new(), Some(secret.into())).unwrap(),
        discovery,
    );
    options.seeds = seeds;
    options.hardware = Hardware {
        cpu_cores: 4,
        memory_mb: 4_096,
        gpus: Vec::new(),
    };
    options.desired_models = desired_models;
    options.heartbeat_interval = Duration::from_millis(50);
    options.discovery_interval = Duration::from_millis(100);
    options.peer_timeout = Duration::from_millis(600);
    options.relay_mode = ClusterRelayMode::Disabled;
    options.bind_addr = Some("127.0.0.1:0".parse().unwrap());
    options.model_host = Some(host);
    options
}

async fn wait_for<F>(timeout: Duration, mut condition: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if condition() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    condition()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_nodes_join_rebalance_reject_unknown_peers_and_recover_on_leave() {
    let desired = BTreeMap::from([
        (
            ModelKey::new("asr", "1"),
            ModelRequirements {
                memory_mb: 256,
                gpu_memory_mb: 0,
                policy: ModelPolicy::default(),
            },
        ),
        (
            ModelKey::new("tts", "1"),
            ModelRequirements {
                memory_mb: 256,
                gpu_memory_mb: 0,
                policy: ModelPolicy::default(),
            },
        ),
    ]);
    let host_one_models = Arc::new(Mutex::new(BTreeSet::new()));
    let host_two_models = Arc::new(Mutex::new(BTreeSet::new()));
    let node_one = start_cluster(options(
        "cluster-secret",
        Vec::new(),
        desired.clone(),
        Arc::new(RecordingHost {
            loaded: host_one_models.clone(),
        }),
    ))
    .await
    .unwrap();
    let seed = node_one.direct_seed().expect("bound local address");
    let node_two = start_cluster(options(
        "cluster-secret",
        vec![seed.clone()],
        desired.clone(),
        Arc::new(RecordingHost {
            loaded: host_two_models.clone(),
        }),
    ))
    .await
    .unwrap();

    assert!(
        wait_for(Duration::from_secs(5), || {
            node_one.state().healthy_nodes(sap_cluster::unix_ms()).len() == 2
                && node_two.state().healthy_nodes(sap_cluster::unix_ms()).len() == 2
        })
        .await,
        "nodes did not join over local iroh gossip"
    );
    assert!(
        wait_for(Duration::from_secs(5), || {
            let one = host_one_models.lock().unwrap().len();
            let two = host_two_models.lock().unwrap().len();
            one + two == 2 && (one == 2 || two == 2)
        })
        .await,
        "pipeline models were not colocated on one node"
    );

    // A validly signed node with the wrong admission secret must be rejected.
    let node_three = start_cluster(options(
        "wrong-secret",
        vec![seed],
        desired,
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
    ))
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        node_one.state().healthy_nodes(sap_cluster::unix_ms()).len(),
        2,
        "unknown peer joined the admitted cluster"
    );
    assert_eq!(
        node_three
            .state()
            .healthy_nodes(sap_cluster::unix_ms())
            .len(),
        1,
        "unknown peer accepted advertisements from the cluster"
    );

    let node_one_holds = host_one_models.lock().unwrap().len() == 2;
    let (holder, survivor, survivor_host) = if node_one_holds {
        (&node_one, &node_two, &host_two_models)
    } else {
        (&node_two, &node_one, &host_one_models)
    };
    holder.shutdown().await.unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || {
            let state = survivor.state();
            let now = sap_cluster::unix_ms();
            state.healthy_nodes(now).len() == 1
                && state.local_advertisement().loaded_models.len() == 2
                && survivor_host.lock().unwrap().len() == 2
        })
        .await,
        "remaining node did not take over after peer left"
    );

    node_three.shutdown().await.unwrap();
    node_one.shutdown().await.unwrap();
    node_two.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replicated_model_loads_on_both_nodes_and_routes_sessions_deterministically() {
    let model = ModelKey::new("asr", "1");
    let desired = BTreeMap::from([(
        model.clone(),
        ModelRequirements {
            memory_mb: 256,
            gpu_memory_mb: 0,
            policy: ModelPolicy::fixed(2),
        },
    )]);
    let host_one_models = Arc::new(Mutex::new(BTreeSet::new()));
    let host_two_models = Arc::new(Mutex::new(BTreeSet::new()));
    let node_one = start_cluster(options(
        "cluster-secret",
        Vec::new(),
        desired.clone(),
        Arc::new(RecordingHost {
            loaded: host_one_models.clone(),
        }),
    ))
    .await
    .unwrap();
    let seed = node_one.direct_seed().expect("bound local address");
    let node_two = start_cluster(options(
        "cluster-secret",
        vec![seed],
        desired,
        Arc::new(RecordingHost {
            loaded: host_two_models.clone(),
        }),
    ))
    .await
    .unwrap();

    assert!(
        wait_for(Duration::from_secs(5), || {
            node_one.state().healthy_nodes(sap_cluster::unix_ms()).len() == 2
                && node_one
                    .placement()
                    .placement(&model)
                    .is_some_and(|placement| placement.nodes.len() == 2)
                && host_one_models.lock().unwrap().contains(&model)
                && host_two_models.lock().unwrap().contains(&model)
        })
        .await,
        "both replicas did not load over local iroh gossip"
    );

    let slots = |free| {
        BTreeMap::from([(
            model.clone(),
            BTreeMap::from([(sap_cluster::WorkKind::Live, free)]),
        )])
    };
    node_one
        .update_local(LocalUpdate {
            free_slots: Some(slots(1)),
            ..LocalUpdate::default()
        })
        .await
        .unwrap();
    node_two
        .update_local(LocalUpdate {
            free_slots: Some(slots(5)),
            ..LocalUpdate::default()
        })
        .await
        .unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || {
            node_one
                .state()
                .advertisement(&node_two.node_id(), sap_cluster::unix_ms())
                .and_then(|ad| ad.free_slots.get(&model))
                .and_then(|kinds| kinds.get(&sap_cluster::WorkKind::Live))
                .copied()
                == Some(5)
        })
        .await,
        "free slot advertisement did not reach peer"
    );
    let route_one = node_one
        .route_session(
            "replica-session",
            std::slice::from_ref(&model),
            sap_cluster::unix_ms(),
        )
        .unwrap();
    let route_two = node_two
        .route_session(
            "replica-session",
            std::slice::from_ref(&model),
            sap_cluster::unix_ms(),
        )
        .unwrap();
    assert_eq!(route_one.primary(), route_two.primary());
    assert!(
        route_one.primary() == Some(&node_one.node_id())
            || route_one.primary() == Some(&node_two.node_id())
    );

    node_one.shutdown().await.unwrap();
    node_two.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn draining_node_keeps_models_loaded_until_shutdown_and_peer_takes_over() {
    let model = ModelKey::new("asr", "1");
    let desired = BTreeMap::from([(
        model.clone(),
        ModelRequirements {
            memory_mb: 256,
            gpu_memory_mb: 0,
            policy: ModelPolicy::default(),
        },
    )]);
    let host_one_models = Arc::new(Mutex::new(BTreeSet::new()));
    let host_two_models = Arc::new(Mutex::new(BTreeSet::new()));
    let node_one = start_cluster(options(
        "cluster-secret",
        Vec::new(),
        desired.clone(),
        Arc::new(RecordingHost {
            loaded: host_one_models.clone(),
        }),
    ))
    .await
    .unwrap();
    let seed = node_one.direct_seed().expect("bound local address");
    let node_two = start_cluster(options(
        "cluster-secret",
        vec![seed],
        desired,
        Arc::new(RecordingHost {
            loaded: host_two_models.clone(),
        }),
    ))
    .await
    .unwrap();

    assert!(
        wait_for(Duration::from_secs(5), || {
            node_one.state().healthy_nodes(sap_cluster::unix_ms()).len() == 2
                && node_two.state().healthy_nodes(sap_cluster::unix_ms()).len() == 2
        })
        .await,
        "nodes did not join over local iroh gossip"
    );
    assert!(
        wait_for(Duration::from_secs(5), || {
            let one = host_one_models.lock().unwrap().len();
            let two = host_two_models.lock().unwrap().len();
            one + two == 1
        })
        .await,
        "model was not loaded on one node"
    );

    let node_one_holds = host_one_models.lock().unwrap().contains(&model);
    let (holder, peer, holder_host, peer_host) = if node_one_holds {
        (&node_one, &node_two, &host_one_models, &host_two_models)
    } else {
        (&node_two, &node_one, &host_two_models, &host_one_models)
    };
    holder
        .update_local(LocalUpdate {
            draining: Some(true),
            ..LocalUpdate::default()
        })
        .await
        .unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || {
            let state = holder.state();
            state.local_advertisement().draining
                && state.healthy_nodes(sap_cluster::unix_ms()).len() == 1
                && peer_host.lock().unwrap().contains(&model)
                && peer
                    .state()
                    .local_advertisement()
                    .loaded_models
                    .contains(&model)
        })
        .await,
        "peer did not take over while the holder drained"
    );
    let route = holder
        .route_session(
            "drain-session",
            std::slice::from_ref(&model),
            sap_cluster::unix_ms(),
        )
        .unwrap();
    assert_eq!(route.primary(), Some(&peer.node_id()));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        holder
            .state()
            .local_advertisement()
            .loaded_models
            .contains(&model),
        "a draining node must keep its models loaded"
    );
    assert!(holder_host.lock().unwrap().contains(&model));

    holder.shutdown().await.unwrap();
    assert!(peer_host.lock().unwrap().contains(&model));
    peer.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_finishing_load_after_drain_stays_loaded() {
    let model = ModelKey::new("asr", "1");
    let desired = BTreeMap::from([(
        model.clone(),
        ModelRequirements {
            memory_mb: 256,
            gpu_memory_mb: 0,
            policy: ModelPolicy::default(),
        },
    )]);
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let loaded = Arc::new(Mutex::new(BTreeSet::new()));
    let host = Arc::new(GatedHost {
        started: started.clone(),
        release: release.clone(),
        loaded: loaded.clone(),
    });
    let node = start_cluster(options("cluster-secret", Vec::new(), desired, host))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("model load did not start");
    node.update_local(LocalUpdate {
        draining: Some(true),
        ..LocalUpdate::default()
    })
    .await
    .unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || {
            node.state().local_advertisement().draining
        })
        .await,
        "draining state was not advertised"
    );
    release.notify_one();
    assert!(
        wait_for(Duration::from_secs(5), || {
            node.state()
                .local_advertisement()
                .loaded_models
                .contains(&model)
        })
        .await,
        "model load did not finish after draining started"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        node.state()
            .local_advertisement()
            .loaded_models
            .contains(&model),
        "a draining node unloaded a model that finished loading after drain began"
    );
    assert!(loaded.lock().unwrap().contains(&model));
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_set_change_unloads_old_pipeline_before_loading_new() {
    let old = [ModelKey::new("asr", "1"), ModelKey::new("tts", "1")];
    let new = [ModelKey::new("asr", "2"), ModelKey::new("tts", "2")];
    let desired = |models: &[ModelKey; 2]| {
        models
            .iter()
            .cloned()
            .map(|model| {
                (
                    model,
                    ModelRequirements {
                        memory_mb: 256,
                        gpu_memory_mb: 0,
                        policy: ModelPolicy::default(),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>()
    };
    let loaded = Arc::new(Mutex::new(BTreeSet::new()));
    let host = Arc::new(ExclusiveHost {
        loaded: loaded.clone(),
        limit: 2,
    });
    let node = start_cluster(options("cluster-secret", Vec::new(), desired(&old), host))
        .await
        .unwrap();
    let old_set: BTreeSet<ModelKey> = old.iter().cloned().collect();
    let new_set: BTreeSet<ModelKey> = new.iter().cloned().collect();
    assert!(
        wait_for(Duration::from_secs(5), || {
            *loaded.lock().unwrap() == old_set
        })
        .await,
        "old pipeline did not load"
    );
    node.update_local(LocalUpdate {
        desired_models: Some(desired(&new)),
        ..LocalUpdate::default()
    })
    .await
    .unwrap();
    assert!(
        wait_for(Duration::from_secs(3), || {
            let loaded_now = loaded.lock().unwrap();
            let advertised = node.state().local_advertisement().loaded_models.clone();
            *loaded_now == new_set && advertised == new_set
        })
        .await,
        "old pipeline was not unloaded before loading the incompatible new set"
    );
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_model_load_does_not_block_heartbeats_timeout_or_shutdown() {
    let desired = BTreeMap::from([(
        ModelKey::new("asr", "1"),
        ModelRequirements {
            memory_mb: 256,
            gpu_memory_mb: 0,
            policy: ModelPolicy::default(),
        },
    )]);
    let mut slow = options(
        "cluster-secret",
        Vec::new(),
        desired.clone(),
        Arc::new(PendingHost),
    );
    slow.heartbeat_interval = Duration::from_millis(40);
    slow.peer_timeout = Duration::from_millis(250);
    slow.model_operation_timeout = Duration::from_millis(150);
    let slow_node = start_cluster(slow).await.unwrap();
    let seed = slow_node.direct_seed().expect("bound local address");

    let mut observer = options(
        "cluster-secret",
        vec![seed],
        desired,
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
    );
    observer.hardware.memory_mb = 64;
    observer.heartbeat_interval = Duration::from_millis(40);
    observer.peer_timeout = Duration::from_millis(250);
    let observer_node = start_cluster(observer).await.unwrap();

    assert!(
        wait_for(Duration::from_secs(5), || {
            slow_node
                .state()
                .healthy_nodes(sap_cluster::unix_ms())
                .len()
                == 2
                && observer_node
                    .state()
                    .healthy_nodes(sap_cluster::unix_ms())
                    .len()
                    == 2
        })
        .await,
        "nodes did not join while the slow model load was pending"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        observer_node
            .state()
            .healthy_nodes(sap_cluster::unix_ms())
            .len(),
        2,
        "a blocked model load must not stop heartbeats or let peers expire"
    );
    assert!(
        slow_node
            .state()
            .local_advertisement()
            .loaded_models
            .is_empty(),
        "a timed-out load must not be advertised as loaded"
    );
    tokio::time::timeout(Duration::from_secs(1), slow_node.shutdown())
        .await
        .expect("shutdown must cancel an in-flight model load")
        .unwrap();
    observer_node.shutdown().await.unwrap();
}

#[derive(Default)]
struct FakeDns {
    txt: Mutex<std::collections::BTreeMap<String, Vec<String>>>,
    addrs: Mutex<std::collections::BTreeMap<String, Vec<std::net::IpAddr>>>,
}

#[async_trait]
impl DiscoveryResolver for FakeDns {
    async fn txt(&self, name: &str) -> Result<Vec<String>, ClusterError> {
        Ok(self
            .txt
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .unwrap_or_default())
    }

    async fn srv(&self, _name: &str) -> Result<Vec<ServiceTarget>, ClusterError> {
        Ok(Vec::new())
    }

    async fn addrs(&self, host: &str) -> Result<Vec<std::net::IpAddr>, ClusterError> {
        Ok(self
            .addrs
            .lock()
            .unwrap()
            .get(host)
            .cloned()
            .unwrap_or_default())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn node_joins_through_stable_name_hostname_record_without_fixed_seed() {
    let model = ModelKey::new("asr", "1");
    let desired = BTreeMap::from([(
        model,
        ModelRequirements {
            memory_mb: 256,
            gpu_memory_mb: 0,
            policy: ModelPolicy::default(),
        },
    )]);
    let seed_node = start_cluster(options(
        "cluster-secret",
        Vec::new(),
        desired.clone(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
    ))
    .await
    .unwrap();
    let seed = seed_node.direct_seed().unwrap();
    let (id, address) = seed.split_once('@').unwrap();
    let socket: std::net::SocketAddr = address.parse().unwrap();
    let dns = Arc::new(FakeDns::default());
    dns.txt.lock().unwrap().insert(
        "_sap._tcp.cluster.internal".into(),
        vec![format!("{id}@gateway-a.cluster.internal:{}", socket.port())],
    );
    dns.addrs
        .lock()
        .unwrap()
        .insert("gateway-a.cluster.internal".into(), vec![socket.ip()]);
    let discovery: Arc<dyn PeerDiscovery> = Arc::new(DnsDiscovery::new(
        vec!["_sap._tcp.cluster.internal".into()],
        dns,
    ));
    let mut joining = ClusterOptions::new(
        "sap-local-test",
        AdmissionPolicy::new(Vec::new(), Some("cluster-secret".into())).unwrap(),
        discovery,
    );
    joining.hardware = Hardware {
        cpu_cores: 4,
        memory_mb: 4_096,
        gpus: Vec::new(),
    };
    joining.desired_models = desired;
    joining.heartbeat_interval = Duration::from_millis(50);
    joining.discovery_interval = Duration::from_millis(100);
    joining.peer_timeout = Duration::from_millis(600);
    joining.relay_mode = ClusterRelayMode::Disabled;
    joining.bind_addr = Some("127.0.0.1:0".parse().unwrap());
    joining.model_host = Some(Arc::new(RecordingHost {
        loaded: Arc::new(Mutex::new(BTreeSet::new())),
    }));
    let follower = start_cluster(joining).await.unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || {
            follower.state().healthy_nodes(sap_cluster::unix_ms()).len() == 2
        })
        .await,
        "stable-name discovery did not join the mesh"
    );
    follower.shutdown().await.unwrap();
    seed_node.shutdown().await.unwrap();
}

struct MutableDiscovery {
    peers: Mutex<Vec<sap_cluster::PeerSeed>>,
}

#[async_trait]
impl PeerDiscovery for MutableDiscovery {
    async fn discover(&self) -> Result<Vec<sap_cluster::PeerSeed>, ClusterError> {
        Ok(self.peers.lock().unwrap().clone())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn initial_discovered_peer_is_cleaned_up_when_record_disappears() {
    let dead_key = iroh::SecretKey::from_bytes(&[77; 32]);
    let dead_id = sap_cluster::NodeId::from_endpoint_id(dead_key.public());
    let dead_addr =
        iroh::EndpointAddr::new(dead_key.public()).with_ip_addr("127.0.0.1:9".parse().unwrap());
    let discovery = Arc::new(MutableDiscovery {
        peers: Mutex::new(vec![sap_cluster::PeerSeed::new(
            dead_id.clone(),
            Some(dead_addr),
            false,
        )]),
    });
    let mut joining = ClusterOptions::new(
        "sap-local-test",
        AdmissionPolicy::new(Vec::new(), Some("cluster-secret".into())).unwrap(),
        discovery.clone(),
    );
    joining.hardware = Hardware {
        cpu_cores: 4,
        memory_mb: 4_096,
        gpus: Vec::new(),
    };
    joining.heartbeat_interval = Duration::from_millis(50);
    joining.discovery_interval = Duration::from_millis(80);
    joining.peer_timeout = Duration::from_millis(300);
    joining.relay_mode = ClusterRelayMode::Disabled;
    joining.bind_addr = Some("127.0.0.1:0".parse().unwrap());
    let node = start_cluster(joining).await.unwrap();
    assert!(node.has_peer_address(&dead_id));
    discovery.peers.lock().unwrap().clear();
    assert!(
        wait_for(Duration::from_secs(2), || !node.has_peer_address(&dead_id)).await,
        "initial discovered peer address was not cleaned after its record disappeared"
    );
    node.shutdown().await.unwrap();
}
