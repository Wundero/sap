use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use sap_cluster::{
    AdmissionPolicy, CapacityTracker, ClusterError, ClusterOptions, ClusterRelayMode,
    ComplianceGate, ComplianceLevel, ComplianceProfile, FreeCapacity, Hardware, ModelHost,
    ModelKey, ModelPolicy, ModelRequirements, NodeId, RemoteAuditRecord, RemoteAuditSink,
    RemoteClientConfig, RemoteCompliance, RemoteInputStream, RemoteLimits, RemoteOpen,
    RemoteOutput, RemoteRefusal, RemoteRequestHeader, RemoteRuntime, RemoteServerEvent,
    StepHandler, StepKind, WorkKind, remote_proof, start_cluster,
};

fn slots(model: &ModelKey, free: u32) -> FreeCapacity {
    BTreeMap::from([(
        model.clone(),
        BTreeMap::from([(WorkKind::Live, free), (WorkKind::Recording, free)]),
    )])
}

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

#[derive(Default)]
struct AuditLog {
    records: Mutex<Vec<RemoteAuditRecord>>,
}

impl AuditLog {
    fn records(&self) -> Vec<RemoteAuditRecord> {
        self.records.lock().unwrap().clone()
    }
}

#[async_trait]
impl RemoteAuditSink for AuditLog {
    async fn record(&self, record: RemoteAuditRecord) -> Result<(), String> {
        self.records.lock().unwrap().push(record);
        Ok(())
    }
}

struct RecordingGate {
    seen: Mutex<Vec<NodeId>>,
    profile: ComplianceProfile,
}

#[async_trait]
impl ComplianceGate for RecordingGate {
    async fn check(&self, request: &RemoteRequestHeader, executor: &NodeId) -> Result<(), String> {
        self.seen.lock().unwrap().push(executor.clone());
        request.compliance.permits(&self.profile)
    }
}

struct EchoHandler {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl StepHandler for EchoHandler {
    async fn execute(
        &self,
        _header: RemoteRequestHeader,
        mut input: RemoteInputStream,
        mut output: RemoteOutput,
    ) -> Result<(), ClusterError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        while let Some(chunk) = input.next().await {
            let chunk = chunk?;
            output.send(Bytes::from(chunk.to_ascii_uppercase())).await?;
        }
        Ok(())
    }
}

fn options(
    secret: &str,
    seeds: Vec<String>,
    desired: BTreeMap<ModelKey, ModelRequirements>,
    host: Arc<dyn ModelHost>,
    memory_mb: u64,
    remote: Option<RemoteRuntime>,
) -> ClusterOptions {
    let discovery: Arc<dyn sap_cluster::PeerDiscovery> =
        Arc::new(sap_cluster::StaticDiscovery::default());
    let mut options = ClusterOptions::new(
        "sap-remote-iroh-test",
        AdmissionPolicy::new(Vec::new(), Some(secret.into())).unwrap(),
        discovery,
    );
    options.seeds = seeds;
    options.hardware = Hardware {
        cpu_cores: 4,
        memory_mb,
        gpus: Vec::new(),
    };
    options.desired_models = desired;
    options.heartbeat_interval = Duration::from_millis(50);
    options.discovery_interval = Duration::from_millis(100);
    options.peer_timeout = Duration::from_millis(1_000);
    options.relay_mode = ClusterRelayMode::Disabled;
    options.bind_addr = Some("127.0.0.1:0".parse().unwrap());
    options.model_host = Some(host);
    options.remote = remote;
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

fn header(request_id: &str, model: &ModelKey) -> RemoteRequestHeader {
    RemoteRequestHeader {
        request_id: request_id.to_owned(),
        work_kind: WorkKind::Live,
        step: StepKind::LiveTranscription,
        required_models: vec![model.clone()],
        compliance: RemoteCompliance::for_level(ComplianceLevel::Private),
    }
}

fn bytes_stream(bytes: &'static [u8]) -> RemoteInputStream {
    Box::pin(stream::once(async move { Ok(Bytes::from_static(bytes)) }))
}

async fn collect_events(mut events: sap_cluster::RemoteEventStream) -> (Vec<u8>, NodeId) {
    let mut output = Vec::new();
    loop {
        match events.recv().await.unwrap().unwrap() {
            RemoteServerEvent::Output(bytes) => output.extend_from_slice(&bytes),
            RemoteServerEvent::Completed(completion) => {
                return (output, completion.executor);
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_remote_step_routes_to_holder_checks_compliance_and_audits_executor() {
    let model = ModelKey::new("asr", "1");
    let desired = BTreeMap::from([(
        model.clone(),
        ModelRequirements {
            memory_mb: 512,
            gpu_memory_mb: 0,
            policy: ModelPolicy::default(),
        },
    )]);
    let loaded = Arc::new(Mutex::new(BTreeSet::new()));
    let calls = Arc::new(AtomicUsize::new(0));
    let audit = Arc::new(AuditLog::default());
    let gate = Arc::new(RecordingGate {
        seen: Mutex::new(Vec::new()),
        profile: ComplianceProfile::local(),
    });
    let tracker = Arc::new(CapacityTracker::new(slots(&model, 2)));
    let mut runtime = RemoteRuntime::new(
        Arc::new(EchoHandler {
            calls: calls.clone(),
        }),
        gate.clone(),
        audit.clone(),
    );
    runtime.capacity = Some(tracker.clone());
    runtime.limits = RemoteLimits::default();

    // Node 1 is too small to host the pipeline, so placement sends the remote step to node 2.
    let node_one = start_cluster(options(
        "cluster-secret",
        Vec::new(),
        desired.clone(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        64,
        None,
    ))
    .await
    .unwrap();
    let seed = node_one.direct_seed().expect("bound local address");
    let mut node_two_options = options(
        "cluster-secret",
        vec![seed],
        desired,
        Arc::new(RecordingHost {
            loaded: loaded.clone(),
        }),
        4_096,
        Some(runtime),
    );
    node_two_options.free_slots = slots(&model, 2);
    let node_two = start_cluster(node_two_options).await.unwrap();

    assert!(
        wait_for(Duration::from_secs(5), || {
            let placement = node_one.placement();
            placement.primary(&model) == Some(&node_two.node_id())
                && loaded.lock().unwrap().contains(&model)
                && node_one
                    .state()
                    .advertisement(&node_two.node_id(), sap_cluster::unix_ms())
                    .is_some()
        })
        .await,
        "node 2 did not become the loaded placement holder"
    );

    let client = node_one.remote_client(RemoteClientConfig {
        request_timeout: Duration::from_secs(2),
        live_timeout: Duration::from_secs(5),
        max_output_bytes: 1024,
    });
    let completed = client
        .execute_bytes(
            header("iroh-1", &model),
            Bytes::from_static(b"hello remote"),
        )
        .await
        .unwrap();
    assert_eq!(completed.node, node_two.node_id());
    assert_eq!(completed.output, b"HELLO REMOTE");
    assert_eq!(completed.completion.executor, node_two.node_id());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(*gate.seen.lock().unwrap(), vec![node_two.node_id()]);
    let records = audit.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].executor, node_two.node_id());
    assert_eq!(records[0].requester, node_one.node_id());
    assert_eq!(records[0].request_id, "iroh-1");
    assert!(records[0].succeeded);

    node_one.shutdown().await.unwrap();
    node_two.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_remote_live_stream_exchanges_chunks_before_input_ends() {
    let model = ModelKey::new("asr", "1");
    let desired = BTreeMap::from([(
        model.clone(),
        ModelRequirements {
            memory_mb: 512,
            gpu_memory_mb: 0,
            policy: ModelPolicy::default(),
        },
    )]);
    let calls = Arc::new(AtomicUsize::new(0));
    let audit = Arc::new(AuditLog::default());
    let runtime = RemoteRuntime::new(
        Arc::new(EchoHandler {
            calls: calls.clone(),
        }),
        Arc::new(RecordingGate {
            seen: Mutex::new(Vec::new()),
            profile: ComplianceProfile::local(),
        }),
        audit.clone(),
    );
    let node_one = start_cluster(options(
        "cluster-secret",
        Vec::new(),
        desired.clone(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        64,
        None,
    ))
    .await
    .unwrap();
    let seed = node_one.direct_seed().expect("bound local address");
    let mut node_two_options = options(
        "cluster-secret",
        vec![seed],
        desired,
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        Some(runtime),
    );
    node_two_options.free_slots = slots(&model, 1);
    let node_two = start_cluster(node_two_options).await.unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || {
            node_one.placement().primary(&model) == Some(&node_two.node_id())
                && node_one
                    .state()
                    .advertisement(&node_two.node_id(), sap_cluster::unix_ms())
                    .is_some()
        })
        .await,
        "remote node did not join"
    );
    let client = node_one.remote_client(RemoteClientConfig {
        request_timeout: Duration::from_secs(2),
        live_timeout: Duration::from_secs(5),
        max_output_bytes: 1024,
    });
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, ClusterError>>(4);
    let input: RemoteInputStream = Box::pin(stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }));
    let mut execution = client
        .execute_stream(header("iroh-live", &model), input)
        .await
        .unwrap();
    assert_eq!(execution.node, node_two.node_id());
    tx.send(Ok(Bytes::from_static(b"one"))).await.unwrap();
    let first = match execution.recv().await.unwrap().unwrap() {
        RemoteServerEvent::Output(bytes) => bytes,
        other => panic!("expected output, got {other:?}"),
    };
    assert_eq!(first, Bytes::from_static(b"ONE"));
    tx.send(Ok(Bytes::from_static(b"two"))).await.unwrap();
    let second = match execution.recv().await.unwrap().unwrap() {
        RemoteServerEvent::Output(bytes) => bytes,
        other => panic!("expected output, got {other:?}"),
    };
    assert_eq!(second, Bytes::from_static(b"TWO"));
    drop(tx);
    let completed = execution.collect().await.unwrap();
    assert_eq!(completed.output, b"ONETWO");
    assert_eq!(completed.completion.executor, node_two.node_id());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(audit.records()[0].executor, node_two.node_id());

    node_one.shutdown().await.unwrap();
    node_two.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_remote_rejects_wrong_secret_and_accepts_valid_proof() {
    let model = ModelKey::new("asr", "1");
    let calls = Arc::new(AtomicUsize::new(0));
    let audit = Arc::new(AuditLog::default());
    let tracker = Arc::new(CapacityTracker::new(slots(&model, 1)));
    let mut runtime = RemoteRuntime::new(
        Arc::new(EchoHandler {
            calls: calls.clone(),
        }),
        Arc::new(RecordingGate {
            seen: Mutex::new(Vec::new()),
            profile: ComplianceProfile::local(),
        }),
        audit,
    );
    runtime.capacity = Some(tracker.clone());
    let mut node_one_options = options(
        "cluster-secret",
        Vec::new(),
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        Some(runtime),
    );
    node_one_options.free_slots = slots(&model, 1);
    let node_one = start_cluster(node_one_options).await.unwrap();
    let seed = node_one.direct_seed().expect("bound local address");

    let intruder = start_cluster(options(
        "wrong-secret",
        vec![seed],
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        None,
    ))
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let request = header("iroh-admission", &model);
    let transport = intruder.remote_transport();
    let wrong_policy = AdmissionPolicy::new(Vec::new(), Some("wrong-secret".into())).unwrap();
    let wrong_proof = remote_proof(&wrong_policy, &intruder.node_id(), &request);
    let refused = transport
        .open(
            &intruder.node_id(),
            &node_one.node_id(),
            request.clone(),
            wrong_proof,
        )
        .await
        .unwrap();
    assert!(
        matches!(
            refused,
            RemoteOpen::Refused(RemoteRefusal::InvalidProof { .. })
        ),
        "unexpected wrong-secret result: {refused:?}"
    );

    let missing = transport
        .open(
            &intruder.node_id(),
            &node_one.node_id(),
            request.clone(),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        missing,
        RemoteOpen::Refused(RemoteRefusal::Unauthorized { .. })
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let good_policy = AdmissionPolicy::new(Vec::new(), Some("cluster-secret".into())).unwrap();
    let good_proof = remote_proof(&good_policy, &intruder.node_id(), &request);
    let open = transport
        .open(
            &intruder.node_id(),
            &node_one.node_id(),
            request,
            good_proof,
        )
        .await
        .unwrap();
    let RemoteOpen::Accepted {
        executor,
        connection,
    } = open
    else {
        panic!("expected accepted request, got {open:?}");
    };
    assert_eq!(executor, node_one.node_id());
    let events = connection.run(bytes_stream(b"ok")).await.unwrap();
    let (output, completed_by) = collect_events(events).await;
    assert_eq!(output, b"OK");
    assert_eq!(completed_by, node_one.node_id());
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    intruder.shutdown().await.unwrap();
    node_one.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_service_limits_are_enforced_over_iroh() {
    let model = ModelKey::new("asr", "1");
    let mut runtime = RemoteRuntime::new(
        Arc::new(EchoHandler {
            calls: Arc::new(AtomicUsize::new(0)),
        }),
        Arc::new(RecordingGate {
            seen: Mutex::new(Vec::new()),
            profile: ComplianceProfile::local(),
        }),
        Arc::new(AuditLog::default()),
    );
    runtime.limits = RemoteLimits {
        max_input_bytes: 4,
        ..RemoteLimits::default()
    };
    let mut node_one_options = options(
        "cluster-secret",
        Vec::new(),
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        Some(runtime),
    );
    node_one_options.free_slots = slots(&model, 1);
    let node_one = start_cluster(node_one_options).await.unwrap();
    let seed = node_one.direct_seed().expect("bound local address");
    let caller = start_cluster(options(
        "cluster-secret",
        vec![seed],
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        None,
    ))
    .await
    .unwrap();
    let request = header("iroh-too-big", &model);
    let admission = AdmissionPolicy::new(Vec::new(), Some("cluster-secret".into())).unwrap();
    let transport = caller.remote_transport();
    let requester = caller.node_id();
    let proof = remote_proof(&admission, &requester, &request);
    let open = transport
        .open(&requester, &node_one.node_id(), request, proof)
        .await
        .unwrap();
    let RemoteOpen::Accepted { connection, .. } = open else {
        panic!("expected accepted");
    };
    let events = connection.run(bytes_stream(b"12345678")).await.unwrap();
    let mut events = events;
    loop {
        match events.recv().await.unwrap() {
            Err(failure) => {
                assert_eq!(
                    failure,
                    sap_cluster::RemoteFailure::PayloadTooLarge { limit: 4 }
                );
                break;
            }
            Ok(RemoteServerEvent::Output(_)) => {}
            Ok(RemoteServerEvent::Completed(_)) => panic!("expected payload limit failure"),
        }
    }
    node_one.shutdown().await.unwrap();
}
