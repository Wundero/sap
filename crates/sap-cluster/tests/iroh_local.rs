use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use sap_cluster::{
    AdmissionPolicy, ClusterError, ClusterOptions, ClusterRelayMode, Hardware, ModelHost, ModelKey,
    ModelRequirements, PeerDiscovery, StaticDiscovery, start_cluster,
};

struct RecordingHost {
    loaded: Arc<Mutex<BTreeSet<ModelKey>>>,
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
            },
        ),
        (
            ModelKey::new("tts", "1"),
            ModelRequirements {
                memory_mb: 256,
                gpu_memory_mb: 0,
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
            one + two == 2 && one > 0 && two > 0
        })
        .await,
        "model placement did not balance across joined nodes"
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

    node_two.shutdown().await.unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || {
            let state = node_one.state();
            let now = sap_cluster::unix_ms();
            state.healthy_nodes(now).len() == 1
                && state.local_advertisement().loaded_models.len() == 2
        })
        .await,
        "remaining node did not take over after peer left"
    );
    assert_eq!(host_one_models.lock().unwrap().len(), 2);

    node_three.shutdown().await.unwrap();
    node_one.shutdown().await.unwrap();
}
