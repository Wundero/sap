use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use iroh::{Endpoint, SecretKey};
use sap_cluster::{
    AdmissionPolicy, CapacityTracker, ClusterError, ClusterOptions, ClusterRelayMode,
    ComplianceGate, ComplianceLevel, ComplianceProfile, FreeCapacity, Hardware, ModelHost,
    ModelKey, ModelPolicy, ModelRequirements, NodeId, REMOTE_MAX_FRAME_BYTES, RemoteAuditRecord,
    RemoteAuditSink, RemoteClientConfig, RemoteCompliance, RemoteFailure, RemoteInputStream,
    RemoteLimits, RemoteOpen, RemoteOutput, RemoteRefusal, RemoteRequestHeader, RemoteRuntime,
    RemoteServerEvent, StepHandler, StepKind, WorkKind, remote_proof, start_cluster,
};
use tokio::io::AsyncWriteExt;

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

struct PendingHandler {
    started: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl StepHandler for PendingHandler {
    async fn execute(
        &self,
        _header: RemoteRequestHeader,
        _input: RemoteInputStream,
        _output: RemoteOutput,
    ) -> Result<(), ClusterError> {
        self.started.notify_one();
        std::future::pending().await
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

fn batch_header(request_id: &str, model: &ModelKey) -> RemoteRequestHeader {
    RemoteRequestHeader {
        request_id: request_id.to_owned(),
        work_kind: WorkKind::Recording,
        step: StepKind::BatchClips,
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
    let mut runtime = RemoteRuntime::new(
        Arc::new(EchoHandler {
            calls: calls.clone(),
        }),
        Arc::new(RecordingGate {
            seen: Mutex::new(Vec::new()),
            profile: ComplianceProfile::local(),
        }),
        audit.clone(),
    );
    runtime.limits = RemoteLimits {
        max_output_bytes: 4,
        live_timeout: Duration::from_millis(150),
        ..RemoteLimits::default()
    };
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
    let started = tokio::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(80)).await;
    tx.send(Ok(Bytes::from_static(b"two"))).await.unwrap();
    let second = match execution.recv().await.unwrap().unwrap() {
        RemoteServerEvent::Output(bytes) => bytes,
        other => panic!("expected output, got {other:?}"),
    };
    assert_eq!(second, Bytes::from_static(b"TWO"));
    tokio::time::sleep(Duration::from_millis(80)).await;
    tx.send(Ok(Bytes::from_static(b"three"))).await.unwrap();
    let third = match execution.recv().await.unwrap().unwrap() {
        RemoteServerEvent::Output(bytes) => bytes,
        other => panic!("expected output, got {other:?}"),
    };
    assert_eq!(third, Bytes::from_static(b"THREE"));
    drop(tx);
    let mut output = Vec::from(&first[..]);
    output.extend_from_slice(&second);
    output.extend_from_slice(&third);
    let completion = loop {
        match execution.recv().await.unwrap().unwrap() {
            RemoteServerEvent::Output(bytes) => output.extend_from_slice(&bytes),
            RemoteServerEvent::Completed(completion) => break completion,
        }
    };
    assert!(started.elapsed() > Duration::from_millis(150));
    assert_eq!(output, b"ONETWOTHREE");
    assert_eq!(completion.executor, node_two.node_id());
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_remote_duplicate_request_id_replays_once_and_rejects_header_mismatch() {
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
    let mut runtime = RemoteRuntime::new(
        Arc::new(EchoHandler {
            calls: calls.clone(),
        }),
        Arc::new(RecordingGate {
            seen: Mutex::new(Vec::new()),
            profile: ComplianceProfile::local(),
        }),
        audit.clone(),
    );
    runtime.capacity = Some(Arc::new(CapacityTracker::new(slots(&model, 2))));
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
    node_two_options.free_slots = slots(&model, 2);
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
        "node 2 did not become the loaded placement holder"
    );
    let client = node_one.remote_client(RemoteClientConfig {
        request_timeout: Duration::from_secs(2),
        live_timeout: Duration::from_secs(5),
        max_output_bytes: 1024,
    });
    let request = batch_header("iroh-dup", &model);
    let first = client
        .execute_bytes(request.clone(), Bytes::from_static(b"hello"))
        .await
        .unwrap();
    let second = client
        .execute_bytes(request.clone(), Bytes::from_static(b"hello"))
        .await
        .unwrap();
    assert_eq!(first.output, b"HELLO");
    assert_eq!(second.output, b"HELLO");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let records = audit.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].executor, node_two.node_id());
    assert_eq!(records[0].requester, node_one.node_id());

    let mut mismatch = request;
    mismatch.compliance = RemoteCompliance::for_level(ComplianceLevel::Open);
    let error = client
        .execute_bytes(mismatch, Bytes::from_static(b"hello"))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ClusterError::RemoteRefused {
            refusal: RemoteRefusal::RequestConflict { .. },
            ..
        }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(audit.records().len(), 1);

    node_one.shutdown().await.unwrap();
    node_two.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_remote_wire_refuses_allowlist_full_and_overloaded_frames() {
    let model = ModelKey::new("asr", "1");
    let allow_policy = AdmissionPolicy::new(
        [NodeId::from_endpoint_id(
            SecretKey::from_bytes(&[9; 32]).public(),
        )],
        None,
    )
    .unwrap();
    let mut allow_options = options(
        "cluster-secret",
        Vec::new(),
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        Some(RemoteRuntime::new(
            Arc::new(EchoHandler {
                calls: Arc::new(AtomicUsize::new(0)),
            }),
            Arc::new(RecordingGate {
                seen: Mutex::new(Vec::new()),
                profile: ComplianceProfile::local(),
            }),
            Arc::new(AuditLog::default()),
        )),
    );
    allow_options.admission = allow_policy;
    let allow_node = start_cluster(allow_options).await.unwrap();

    let mut full_runtime = RemoteRuntime::new(
        Arc::new(EchoHandler {
            calls: Arc::new(AtomicUsize::new(0)),
        }),
        Arc::new(RecordingGate {
            seen: Mutex::new(Vec::new()),
            profile: ComplianceProfile::local(),
        }),
        Arc::new(AuditLog::default()),
    );
    full_runtime.capacity = Some(Arc::new(CapacityTracker::new(slots(&model, 0))));
    let mut full_options = options(
        "cluster-secret",
        Vec::new(),
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        Some(full_runtime),
    );
    full_options.free_slots = slots(&model, 0);
    let full_node = start_cluster(full_options).await.unwrap();

    let started = Arc::new(tokio::sync::Notify::new());
    let mut overload_runtime = RemoteRuntime::new(
        Arc::new(PendingHandler {
            started: started.clone(),
        }),
        Arc::new(RecordingGate {
            seen: Mutex::new(Vec::new()),
            profile: ComplianceProfile::local(),
        }),
        Arc::new(AuditLog::default()),
    );
    overload_runtime.capacity = Some(Arc::new(CapacityTracker::new(slots(&model, 2))));
    overload_runtime.limits = RemoteLimits {
        max_in_flight: 1,
        ..RemoteLimits::default()
    };
    let mut overload_options = options(
        "cluster-secret",
        Vec::new(),
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        Some(overload_runtime),
    );
    overload_options.free_slots = slots(&model, 2);
    let overload_node = start_cluster(overload_options).await.unwrap();

    let seeds = vec![
        allow_node.direct_seed().unwrap(),
        full_node.direct_seed().unwrap(),
        overload_node.direct_seed().unwrap(),
    ];
    let caller = start_cluster(options(
        "cluster-secret",
        seeds,
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        None,
    ))
    .await
    .unwrap();
    let transport = caller.remote_transport();
    let caller_id = caller.node_id();
    let admission = AdmissionPolicy::new(Vec::new(), Some("cluster-secret".into())).unwrap();

    let allow_request = batch_header("wire-allowlist", &model);
    let refused = transport
        .open(&caller_id, &allow_node.node_id(), allow_request, None)
        .await
        .unwrap();
    assert!(matches!(
        refused,
        RemoteOpen::Refused(RemoteRefusal::Unauthorized { .. })
    ));

    let full_request = batch_header("wire-full", &model);
    let full_proof = remote_proof(&admission, &caller_id, &full_request);
    let refused = transport
        .open(&caller_id, &full_node.node_id(), full_request, full_proof)
        .await
        .unwrap();
    assert!(matches!(
        refused,
        RemoteOpen::Refused(RemoteRefusal::NodeFull { .. })
    ));

    let first = batch_header("wire-overload-one", &model);
    let first_proof = remote_proof(&admission, &caller_id, &first);
    let accepted = transport
        .open(&caller_id, &overload_node.node_id(), first, first_proof)
        .await
        .unwrap();
    assert!(matches!(accepted, RemoteOpen::Accepted { .. }));
    started.notified().await;
    let second = batch_header("wire-overload-two", &model);
    let second_proof = remote_proof(&admission, &caller_id, &second);
    let refused = transport
        .open(&caller_id, &overload_node.node_id(), second, second_proof)
        .await
        .unwrap();
    assert!(matches!(
        refused,
        RemoteOpen::Refused(RemoteRefusal::Overloaded)
    ));
    drop(accepted);

    caller.shutdown().await.unwrap();
    allow_node.shutdown().await.unwrap();
    full_node.shutdown().await.unwrap();
    overload_node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_remote_header_and_full_frame_limits_return_structured_failures() {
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
        audit.clone(),
    );
    runtime.capacity = Some(tracker.clone());
    runtime.limits = RemoteLimits {
        max_header_bytes: 400,
        ..RemoteLimits::default()
    };
    let mut node_options = options(
        "cluster-secret",
        Vec::new(),
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        Some(runtime),
    );
    node_options.free_slots = slots(&model, 1);
    let node = start_cluster(node_options).await.unwrap();
    let caller = start_cluster(options(
        "cluster-secret",
        vec![node.direct_seed().unwrap()],
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        None,
    ))
    .await
    .unwrap();
    let transport = caller.remote_transport();
    let caller_id = caller.node_id();
    let admission = AdmissionPolicy::new(Vec::new(), Some("cluster-secret".into())).unwrap();

    let mut oversized = batch_header("boundary", &model);
    oversized.required_models = vec![ModelKey::new("m".repeat(500), "1")];
    let proof = remote_proof(&admission, &caller_id, &oversized);
    let refused = transport
        .open(&caller_id, &node.node_id(), oversized, proof)
        .await
        .unwrap();
    assert!(
        matches!(
            refused,
            RemoteOpen::Failed(RemoteFailure::PayloadTooLarge { limit: 400 })
        ),
        "unexpected header boundary result: {refused:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(audit.records().is_empty());

    let mut huge = batch_header("huge-frame", &model);
    huge.required_models = (0..1_200)
        .map(|index| ModelKey::new(format!("{index:04}{}", "a".repeat(1_000)), "1"))
        .collect();
    let refused = transport
        .open(&caller_id, &node.node_id(), huge, None)
        .await
        .unwrap();
    assert!(matches!(
        refused,
        RemoteOpen::Failed(RemoteFailure::PayloadTooLarge { limit })
            if limit == u64::try_from(REMOTE_MAX_FRAME_BYTES).unwrap()
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(audit.records().is_empty());

    let normal = batch_header("after-boundary", &model);
    let proof = remote_proof(&admission, &caller_id, &normal);
    let open = transport
        .open(&caller_id, &node.node_id(), normal, proof)
        .await
        .unwrap();
    let RemoteOpen::Accepted { connection, .. } = open else {
        panic!("expected accepted after boundary failures");
    };
    let events = connection.run(bytes_stream(b"ok")).await.unwrap();
    let (output, executor) = collect_events(events).await;
    assert_eq!(output, b"OK");
    assert_eq!(executor, node.node_id());
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    caller.shutdown().await.unwrap();
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_remote_handshake_timeout_and_connection_cap_close_idle_connections() {
    let model = ModelKey::new("asr", "1");
    let runtime_for = |limits: RemoteLimits| {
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
        runtime.capacity = Some(Arc::new(CapacityTracker::new(slots(&model, 1))));
        runtime.limits = limits;
        runtime
    };
    let mut timeout_options = options(
        "cluster-secret",
        Vec::new(),
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        Some(runtime_for(RemoteLimits {
            handshake_timeout: Duration::from_millis(80),
            ..RemoteLimits::default()
        })),
    );
    timeout_options.free_slots = slots(&model, 1);
    let timeout_node = start_cluster(timeout_options).await.unwrap();
    let mut cap_options = options(
        "cluster-secret",
        Vec::new(),
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        Some(runtime_for(RemoteLimits {
            handshake_timeout: Duration::from_secs(2),
            max_connections: 1,
            ..RemoteLimits::default()
        })),
    );
    cap_options.free_slots = slots(&model, 1);
    let cap_node = start_cluster(cap_options).await.unwrap();

    let raw_endpoint = |byte: u8| async move {
        Endpoint::builder(iroh::endpoint::presets::Minimal)
            .secret_key(SecretKey::from_bytes(&[byte; 32]))
            .bind()
            .await
            .unwrap()
    };
    let ep_timeout = raw_endpoint(41).await;
    let connection = ep_timeout
        .connect(timeout_node.endpoint_addr(), sap_cluster::REMOTE_ALPN)
        .await
        .unwrap();
    let _bi = connection.open_bi().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), connection.closed())
        .await
        .expect("idle handshake was not timed out");

    let ep_one = raw_endpoint(42).await;
    let ep_two = raw_endpoint(43).await;
    let connection_one = ep_one
        .connect(cap_node.endpoint_addr(), sap_cluster::REMOTE_ALPN)
        .await
        .unwrap();
    let _bi_one = connection_one.open_bi().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    if let Ok(connection_two) = ep_two
        .connect(cap_node.endpoint_addr(), sap_cluster::REMOTE_ALPN)
        .await
    {
        let _bi_two = connection_two.open_bi().await;
        tokio::time::timeout(Duration::from_secs(2), connection_two.closed())
            .await
            .expect("connection cap did not close excess connection");
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(100), connection_one.closed())
            .await
            .is_err(),
        "first connection should still hold the single connection slot"
    );
    connection_one.close(0_u32.into(), b"done");
    ep_timeout.close().await;
    ep_one.close().await;
    ep_two.close().await;
    timeout_node.shutdown().await.unwrap();
    cap_node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_dropping_remote_event_stream_cancels_execution_and_releases_capacity() {
    let model = ModelKey::new("asr", "1");
    let tracker = Arc::new(CapacityTracker::new(slots(&model, 1)));
    let started = Arc::new(tokio::sync::Notify::new());
    let mut runtime = RemoteRuntime::new(
        Arc::new(PendingHandler {
            started: started.clone(),
        }),
        Arc::new(RecordingGate {
            seen: Mutex::new(Vec::new()),
            profile: ComplianceProfile::local(),
        }),
        Arc::new(AuditLog::default()),
    );
    runtime.capacity = Some(tracker.clone());
    runtime.limits = RemoteLimits {
        max_in_flight: 1,
        ..RemoteLimits::default()
    };
    let mut node_options = options(
        "cluster-secret",
        Vec::new(),
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        Some(runtime),
    );
    node_options.free_slots = slots(&model, 1);
    let node = start_cluster(node_options).await.unwrap();
    let caller = start_cluster(options(
        "cluster-secret",
        vec![node.direct_seed().unwrap()],
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        None,
    ))
    .await
    .unwrap();
    let request = batch_header("iroh-cancel", &model);
    let admission = AdmissionPolicy::new(Vec::new(), Some("cluster-secret".into())).unwrap();
    let proof = remote_proof(&admission, &caller.node_id(), &request);
    let open = caller
        .remote_transport()
        .open(&caller.node_id(), &node.node_id(), request, proof)
        .await
        .unwrap();
    let RemoteOpen::Accepted { connection, .. } = open else {
        panic!("expected accepted");
    };
    let events = connection
        .run(Box::pin(stream::pending::<Result<Bytes, ClusterError>>()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .expect("handler did not start");
    assert_eq!(tracker.free_slots()[&model][&WorkKind::Recording], 0);
    drop(events);
    assert!(
        wait_for(Duration::from_secs(2), || {
            tracker.free_slots()[&model][&WorkKind::Recording] == 1
        })
        .await,
        "dropping the iroh event stream did not cancel the handler and release capacity"
    );
    caller.shutdown().await.unwrap();
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_remote_truncated_input_end_is_not_audited_as_success() {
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
        audit.clone(),
    );
    runtime.capacity = Some(tracker);
    let mut node_options = options(
        "cluster-secret",
        Vec::new(),
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        Some(runtime),
    );
    node_options.free_slots = slots(&model, 1);
    let node = start_cluster(node_options).await.unwrap();

    let raw_key = SecretKey::from_bytes(&[44; 32]);
    let raw_id = NodeId::from_endpoint_id(raw_key.public());
    let ep = Endpoint::builder(iroh::endpoint::presets::Minimal)
        .secret_key(raw_key)
        .bind()
        .await
        .unwrap();
    let connection = ep
        .connect(node.endpoint_addr(), sap_cluster::REMOTE_ALPN)
        .await
        .unwrap();
    let (mut send, mut recv) = connection.open_bi().await.unwrap();
    let request = batch_header("truncated-fin", &model);
    let admission = AdmissionPolicy::new(Vec::new(), Some("cluster-secret".into())).unwrap();
    let proof = remote_proof(&admission, &raw_id, &request);
    let payload =
        serde_json::to_vec(&serde_json::json!({"header": request, "proof": proof})).unwrap();
    send.write_all(&[1_u8]).await.unwrap();
    send.write_all(&(u32::try_from(payload.len()).unwrap()).to_be_bytes())
        .await
        .unwrap();
    send.write_all(&payload).await.unwrap();
    send.flush().await.unwrap();
    let mut header = [0_u8; 5];
    recv.read_exact(&mut header).await.unwrap();
    assert_eq!(header[0], 0x81, "expected accepted frame");
    let len = usize::try_from(u32::from_be_bytes(header[1..].try_into().unwrap())).unwrap();
    let mut accepted_payload = vec![0_u8; len];
    recv.read_exact(&mut accepted_payload).await.unwrap();
    send.finish().unwrap();
    assert!(
        wait_for(Duration::from_secs(2), || !audit.records().is_empty()).await,
        "truncated input was not audited"
    );
    let records = audit.records();
    assert_eq!(records.len(), 1);
    assert!(!records[0].succeeded, "truncated input audited as success");
    assert!(
        records[0].error.as_deref().unwrap_or("").contains("cancel"),
        "unexpected truncated-input audit error: {:?}",
        records[0].error
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    connection.close(0_u32.into(), b"done");
    ep.close().await;
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_remote_duplicate_waiter_cancels_when_client_disconnects() {
    let model = ModelKey::new("asr", "1");
    let started = Arc::new(tokio::sync::Notify::new());
    let mut runtime = RemoteRuntime::new(
        Arc::new(PendingHandler {
            started: started.clone(),
        }),
        Arc::new(RecordingGate {
            seen: Mutex::new(Vec::new()),
            profile: ComplianceProfile::local(),
        }),
        Arc::new(AuditLog::default()),
    );
    runtime.capacity = Some(Arc::new(CapacityTracker::new(slots(&model, 2))));
    runtime.limits = RemoteLimits {
        max_in_flight: 2,
        max_connections: 2,
        ..RemoteLimits::default()
    };
    let mut node_options = options(
        "cluster-secret",
        Vec::new(),
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        Some(runtime),
    );
    node_options.free_slots = slots(&model, 2);
    let node = start_cluster(node_options).await.unwrap();
    let caller = start_cluster(options(
        "cluster-secret",
        vec![node.direct_seed().unwrap()],
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        None,
    ))
    .await
    .unwrap();
    let admission = AdmissionPolicy::new(Vec::new(), Some("cluster-secret".into())).unwrap();
    let transport = caller.remote_transport();
    let request = batch_header("dup-wait", &model);
    let proof = remote_proof(&admission, &caller.node_id(), &request);
    let first = transport
        .open(
            &caller.node_id(),
            &node.node_id(),
            request.clone(),
            proof.clone(),
        )
        .await
        .unwrap();
    let RemoteOpen::Accepted { connection, .. } = first else {
        panic!("expected accepted");
    };
    let events = connection
        .run(Box::pin(stream::pending::<Result<Bytes, ClusterError>>()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .expect("first handler did not start");

    let second_transport = transport.clone();
    let second_caller = caller.node_id();
    let second_node = node.node_id();
    let second_request = request.clone();
    let second_proof = proof.clone();
    let second = tokio::spawn(async move {
        second_transport
            .open(&second_caller, &second_node, second_request, second_proof)
            .await
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    second.abort();
    let _ = second.await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    let third_request = batch_header("after-dup-cancel", &model);
    let third_proof = remote_proof(&admission, &caller.node_id(), &third_request);
    let third = tokio::time::timeout(
        Duration::from_secs(2),
        transport.open(
            &caller.node_id(),
            &node.node_id(),
            third_request,
            third_proof,
        ),
    )
    .await
    .expect("third connection timed out")
    .unwrap();
    assert!(
        matches!(third, RemoteOpen::Accepted { .. }),
        "duplicate waiter kept its connection permit after disconnect"
    );
    drop(third);
    drop(events);
    caller.shutdown().await.unwrap();
    node.shutdown().await.unwrap();
}

struct SlowDrainHandler {
    processed: Arc<AtomicUsize>,
    error: Arc<Mutex<Option<String>>>,
}

#[async_trait]
impl StepHandler for SlowDrainHandler {
    async fn execute(
        &self,
        _header: RemoteRequestHeader,
        mut input: RemoteInputStream,
        mut output: RemoteOutput,
    ) -> Result<(), ClusterError> {
        loop {
            match input.next().await {
                Some(Ok(chunk)) => {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    self.processed.fetch_add(1, Ordering::SeqCst);
                    output.send(chunk).await?;
                }
                Some(Err(error)) => {
                    *self.error.lock().unwrap() = Some(error.to_string());
                    return Err(error);
                }
                None => return Ok(()),
            }
        }
    }
}

async fn raw_write_frame(send: &mut iroh::endpoint::SendStream, kind: u8, payload: &[u8]) {
    send.write_all(&[kind]).await.unwrap();
    send.write_all(&u32::try_from(payload.len()).unwrap().to_be_bytes())
        .await
        .unwrap();
    send.write_all(payload).await.unwrap();
    send.flush().await.unwrap();
}

async fn raw_open_request(
    ep: &Endpoint,
    node: &sap_cluster::ClusterHandle,
    raw_id: &NodeId,
    request: &RemoteRequestHeader,
) -> (
    iroh::endpoint::Connection,
    iroh::endpoint::SendStream,
    iroh::endpoint::RecvStream,
) {
    let connection = ep
        .connect(node.endpoint_addr(), sap_cluster::REMOTE_ALPN)
        .await
        .unwrap();
    let (mut send, mut recv) = connection.open_bi().await.unwrap();
    let admission = AdmissionPolicy::new(Vec::new(), Some("cluster-secret".into())).unwrap();
    let proof = remote_proof(&admission, raw_id, request);
    let payload =
        serde_json::to_vec(&serde_json::json!({"header": request, "proof": proof})).unwrap();
    raw_write_frame(&mut send, 1, &payload).await;
    let mut header = [0_u8; 5];
    recv.read_exact(&mut header).await.unwrap();
    assert_eq!(header[0], 0x81, "expected accepted frame");
    let len = usize::try_from(u32::from_be_bytes(header[1..].try_into().unwrap())).unwrap();
    let mut accepted_payload = vec![0_u8; len];
    recv.read_exact(&mut accepted_payload).await.unwrap();
    (connection, send, recv)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_slow_handler_drains_filled_channel_then_sees_truncation_error() {
    let model = ModelKey::new("asr", "1");
    let processed = Arc::new(AtomicUsize::new(0));
    let error = Arc::new(Mutex::new(None));
    let audit = Arc::new(AuditLog::default());
    let mut runtime = RemoteRuntime::new(
        Arc::new(SlowDrainHandler {
            processed: processed.clone(),
            error: error.clone(),
        }),
        Arc::new(RecordingGate {
            seen: Mutex::new(Vec::new()),
            profile: ComplianceProfile::local(),
        }),
        audit.clone(),
    );
    runtime.capacity = Some(Arc::new(CapacityTracker::new(slots(&model, 1))));
    runtime.limits = RemoteLimits {
        channel_capacity: 1,
        ..RemoteLimits::default()
    };
    let mut node_options = options(
        "cluster-secret",
        Vec::new(),
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        Some(runtime),
    );
    node_options.free_slots = slots(&model, 1);
    let node = start_cluster(node_options).await.unwrap();
    let raw_key = SecretKey::from_bytes(&[45; 32]);
    let raw_id = NodeId::from_endpoint_id(raw_key.public());
    let ep = Endpoint::builder(iroh::endpoint::presets::Minimal)
        .secret_key(raw_key)
        .bind()
        .await
        .unwrap();
    let (connection, mut send, _recv) =
        raw_open_request(&ep, &node, &raw_id, &batch_header("slow-truncated", &model)).await;
    for chunk in [b"a".as_slice(), b"b", b"c"] {
        raw_write_frame(&mut send, 2, chunk).await;
    }
    send.finish().unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || !audit.records().is_empty()).await,
        "truncated slow drain was not audited"
    );
    let records = audit.records();
    assert_eq!(records.len(), 1);
    assert!(
        !records[0].succeeded,
        "truncated input was audited as success after slow drain"
    );
    assert!(records[0].error.as_deref().unwrap_or("").contains("cancel"));
    assert_eq!(processed.load(Ordering::SeqCst), 3);
    assert!(
        error
            .lock()
            .unwrap()
            .as_deref()
            .unwrap_or("")
            .contains("cancel")
    );
    connection.close(0_u32.into(), b"done");
    ep.close().await;
    node.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iroh_oversized_input_frame_preserves_payload_limit_error() {
    let model = ModelKey::new("asr", "1");
    let calls = Arc::new(AtomicUsize::new(0));
    let audit = Arc::new(AuditLog::default());
    let mut runtime = RemoteRuntime::new(
        Arc::new(EchoHandler {
            calls: calls.clone(),
        }),
        Arc::new(RecordingGate {
            seen: Mutex::new(Vec::new()),
            profile: ComplianceProfile::local(),
        }),
        audit.clone(),
    );
    runtime.capacity = Some(Arc::new(CapacityTracker::new(slots(&model, 1))));
    let mut node_options = options(
        "cluster-secret",
        Vec::new(),
        BTreeMap::new(),
        Arc::new(RecordingHost {
            loaded: Arc::new(Mutex::new(BTreeSet::new())),
        }),
        4_096,
        Some(runtime),
    );
    node_options.free_slots = slots(&model, 1);
    let node = start_cluster(node_options).await.unwrap();
    let raw_key = SecretKey::from_bytes(&[46; 32]);
    let raw_id = NodeId::from_endpoint_id(raw_key.public());
    let ep = Endpoint::builder(iroh::endpoint::presets::Minimal)
        .secret_key(raw_key)
        .bind()
        .await
        .unwrap();
    let (connection, mut send, mut recv) = raw_open_request(
        &ep,
        &node,
        &raw_id,
        &batch_header("oversized-input", &model),
    )
    .await;
    send.write_all(&[2_u8]).await.unwrap();
    send.write_all(&u32::MAX.to_be_bytes()).await.unwrap();
    send.flush().await.unwrap();
    let mut header = [0_u8; 5];
    tokio::time::timeout(Duration::from_secs(2), recv.read_exact(&mut header))
        .await
        .expect("no failure frame")
        .unwrap();
    assert_eq!(header[0], 0x83, "expected failed frame");
    let len = usize::try_from(u32::from_be_bytes(header[1..].try_into().unwrap())).unwrap();
    let mut payload = vec![0_u8; len];
    recv.read_exact(&mut payload).await.unwrap();
    let text = String::from_utf8_lossy(&payload);
    assert!(
        text.contains("payload_too_large"),
        "expected structured payload limit failure, got {text}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let records = audit.records();
    assert_eq!(records.len(), 1);
    assert!(!records[0].succeeded);
    assert!(
        records[0]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("payload exceeded"),
        "unexpected audit error: {:?}",
        records[0].error
    );
    connection.close(0_u32.into(), b"done");
    ep.close().await;
    node.shutdown().await.unwrap();
}
