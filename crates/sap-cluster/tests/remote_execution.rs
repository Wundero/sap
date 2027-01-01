use std::collections::{BTreeMap, BTreeSet};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{Stream, StreamExt, stream};
use iroh::SecretKey;
use sap_cluster::{
    AdmissionPolicy, CapacityTracker, ClusterEnvelope, ClusterError, ClusterMessage, ClusterState,
    ComplianceGate, ComplianceLevel, ComplianceProfile, FreeCapacity, Hardware, ModelKey,
    ModelRequirements, NodeAdvertisement, NodeId, NodeLoad, Placement, PlacementPlan, RemoteAccept,
    RemoteAccepted, RemoteAcceptedConnection, RemoteAuditRecord, RemoteAuditSink, RemoteClient,
    RemoteClientConfig, RemoteCluster, RemoteCompliance, RemoteEventStream, RemoteFailure,
    RemoteInputStream, RemoteLimits, RemoteOpen, RemoteOutput, RemoteRefusal, RemoteRequestHeader,
    RemoteServerEvent, RemoteService, RemoteTransport, StepHandler, StepKind, WorkKind,
    remote_proof,
};
use tokio::sync::{Notify, mpsc};

fn key(byte: u8) -> SecretKey {
    SecretKey::from_bytes(&[byte; 32])
}

fn node_id(byte: u8) -> NodeId {
    NodeId::from_endpoint_id(key(byte).public())
}

fn model() -> ModelKey {
    ModelKey::new("asr", "1")
}

fn header(request_id: &str) -> RemoteRequestHeader {
    RemoteRequestHeader {
        request_id: request_id.to_owned(),
        work_kind: WorkKind::Live,
        step: StepKind::LiveTranscription,
        required_models: vec![model()],
        compliance: RemoteCompliance::for_level(ComplianceLevel::Private),
    }
}

fn batch_header(request_id: &str) -> RemoteRequestHeader {
    RemoteRequestHeader {
        request_id: request_id.to_owned(),
        work_kind: WorkKind::Recording,
        step: StepKind::BatchClips,
        required_models: vec![model()],
        compliance: RemoteCompliance::for_level(ComplianceLevel::Private),
    }
}

fn ad(byte: u8) -> NodeAdvertisement {
    NodeAdvertisement {
        id: node_id(byte),
        hardware: Hardware {
            cpu_cores: 8,
            memory_mb: 4_096,
            gpus: Vec::new(),
        },
        loaded_models: BTreeSet::from([model()]),
        load: NodeLoad::default(),
        desired_models: BTreeMap::from([(
            model(),
            ModelRequirements {
                memory_mb: 256,
                gpu_memory_mb: 0,
                policy: Default::default(),
            },
        )]),
        draining: false,
        free_slots: free_slots(1),
        zone: None,
    }
}

fn free_slots(free: u32) -> FreeCapacity {
    BTreeMap::from([(
        model(),
        BTreeMap::from([
            (WorkKind::Live, free),
            (WorkKind::LiveFinal, free),
            (WorkKind::Correction, free),
            (WorkKind::Recording, free),
        ]),
    )])
}

fn capacity(free: u32) -> Arc<CapacityTracker> {
    Arc::new(CapacityTracker::new(free_slots(free)))
}

struct StaticCompliance {
    profile: ComplianceProfile,
}

#[async_trait]
impl ComplianceGate for StaticCompliance {
    async fn check(&self, request: &RemoteRequestHeader, _executor: &NodeId) -> Result<(), String> {
        request.compliance.permits(&self.profile)
    }
}

fn local_compliance() -> Arc<dyn ComplianceGate> {
    Arc::new(StaticCompliance {
        profile: ComplianceProfile::local(),
    })
}

fn denying_compliance() -> Arc<dyn ComplianceGate> {
    Arc::new(StaticCompliance {
        profile: ComplianceProfile::unknown_remote(),
    })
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

struct GatedAudit {
    records: Mutex<Vec<RemoteAuditRecord>>,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl RemoteAuditSink for GatedAudit {
    async fn record(&self, record: RemoteAuditRecord) -> Result<(), String> {
        self.started.notify_one();
        self.release.notified().await;
        self.records.lock().unwrap().push(record);
        Ok(())
    }
}

struct EchoHandler {
    calls: Arc<AtomicUsize>,
    gate: Option<Arc<Notify>>,
    started: Option<Arc<Notify>>,
}

impl EchoHandler {
    fn new(calls: Arc<AtomicUsize>) -> Self {
        Self {
            calls,
            gate: None,
            started: None,
        }
    }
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
        if let Some(started) = &self.started {
            started.notify_one();
        }
        if let Some(gate) = &self.gate {
            gate.notified().await;
        }
        while let Some(chunk) = input.next().await {
            let chunk = chunk?;
            output.send(Bytes::from(chunk.to_ascii_uppercase())).await?;
        }
        Ok(())
    }
}

struct CountingHandler {
    sent: Arc<AtomicUsize>,
    chunks: usize,
}

#[async_trait]
impl StepHandler for CountingHandler {
    async fn execute(
        &self,
        _header: RemoteRequestHeader,
        _input: RemoteInputStream,
        mut output: RemoteOutput,
    ) -> Result<(), ClusterError> {
        for index in 0..self.chunks {
            output.send(Bytes::from(format!("chunk-{index}"))).await?;
            self.sent.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

struct PendingHandler {
    started: Arc<Notify>,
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

fn make_service(
    byte: u8,
    admission: AdmissionPolicy,
    capacity: Arc<CapacityTracker>,
    handler: Arc<dyn StepHandler>,
    compliance: Arc<dyn ComplianceGate>,
    audit: Arc<dyn RemoteAuditSink>,
    limits: RemoteLimits,
) -> Arc<RemoteService> {
    Arc::new(RemoteService::new(
        node_id(byte),
        admission,
        capacity,
        handler,
        compliance,
        audit,
        limits,
    ))
}

fn bytes_stream(bytes: &[u8]) -> RemoteInputStream {
    let bytes = Bytes::copy_from_slice(bytes);
    Box::pin(stream::once(async move { Ok(bytes) }))
}

struct TestCluster {
    node_id: NodeId,
    admission: AdmissionPolicy,
    state: ClusterState,
    placement: PlacementPlan,
}

impl RemoteCluster for TestCluster {
    fn node_id(&self) -> NodeId {
        self.node_id.clone()
    }

    fn admission(&self) -> AdmissionPolicy {
        self.admission.clone()
    }

    fn state(&self) -> ClusterState {
        self.state.clone()
    }

    fn placement(&self) -> PlacementPlan {
        self.placement.clone()
    }
}

fn cluster(
    local_byte: u8,
    local_ad: NodeAdvertisement,
    peers: Vec<(u8, NodeAdvertisement)>,
    admission: AdmissionPolicy,
) -> Arc<TestCluster> {
    let mut state = ClusterState::new(local_ad, admission.clone(), u64::MAX).unwrap();
    let mut placement_nodes = vec![node_id(local_byte)];
    for (byte, advertisement) in peers {
        let envelope = ClusterEnvelope::seal(
            &key(byte),
            1,
            1,
            ClusterMessage::Advertisement(advertisement),
            None,
        )
        .unwrap();
        state.receive(envelope, 100).unwrap();
        placement_nodes.push(node_id(byte));
    }
    let placement = PlacementPlan {
        placements: BTreeMap::from([(model(), Placement::new(placement_nodes))]),
    };
    Arc::new(TestCluster {
        node_id: node_id(local_byte),
        admission,
        state,
        placement,
    })
}

struct MockTransport {
    services: Mutex<BTreeMap<NodeId, Arc<RemoteService>>>,
    hang: Mutex<BTreeSet<NodeId>>,
    errors: Mutex<BTreeMap<NodeId, String>>,
}

impl MockTransport {
    fn new(services: Vec<Arc<RemoteService>>) -> Self {
        Self {
            services: Mutex::new(
                services
                    .into_iter()
                    .map(|service| (service.node_id().clone(), service))
                    .collect(),
            ),
            hang: Mutex::new(BTreeSet::new()),
            errors: Mutex::new(BTreeMap::new()),
        }
    }

    fn hang(&self, node: NodeId) {
        self.hang.lock().unwrap().insert(node);
    }

    fn fail(&self, node: NodeId, message: &str) {
        self.errors.lock().unwrap().insert(node, message.to_owned());
    }
}

struct MockConnection {
    service: Arc<RemoteService>,
    accepted: RemoteAccepted,
}

#[async_trait]
impl RemoteAcceptedConnection for MockConnection {
    async fn run(
        self: Box<Self>,
        input: RemoteInputStream,
    ) -> Result<RemoteEventStream, ClusterError> {
        Ok(self.service.execute(self.accepted, input))
    }
}

#[async_trait]
impl RemoteTransport for MockTransport {
    async fn open(
        &self,
        requester: &NodeId,
        target: &NodeId,
        header: RemoteRequestHeader,
        proof: Option<String>,
    ) -> Result<RemoteOpen, ClusterError> {
        if self.hang.lock().unwrap().contains(target) {
            std::future::pending::<()>().await;
        }
        if let Some(message) = self.errors.lock().unwrap().get(target).cloned() {
            return Err(ClusterError::Runtime(message));
        }
        let service = self
            .services
            .lock()
            .unwrap()
            .get(target)
            .cloned()
            .ok_or_else(|| ClusterError::RemoteTimeout {
                node: target.clone(),
                request_id: header.request_id.clone(),
            })?;
        match service.accept(requester.clone(), header, proof).await {
            RemoteAccept::Refused(refusal) => Ok(RemoteOpen::Refused(refusal)),
            RemoteAccept::Failed(failure) => Ok(RemoteOpen::Failed(failure)),
            RemoteAccept::Accepted(accepted) => {
                let executor = accepted.executor().clone();
                Ok(RemoteOpen::Accepted {
                    executor,
                    connection: Box::new(MockConnection {
                        service,
                        accepted: *accepted,
                    }),
                })
            }
        }
    }
}

fn config() -> RemoteClientConfig {
    RemoteClientConfig {
        request_timeout: Duration::from_millis(200),
        live_timeout: Duration::from_secs(2),
        max_output_bytes: 1024,
    }
}

fn make_client(
    cluster: Arc<TestCluster>,
    local: Option<Arc<RemoteService>>,
    transport: Arc<MockTransport>,
) -> RemoteClient {
    RemoteClient::new(cluster, local, Some(transport), config())
}

#[tokio::test]
async fn remote_request_response_checks_compliance_and_audits_executor_node() {
    let calls = Arc::new(AtomicUsize::new(0));
    let audit = Arc::new(AuditLog::default());
    let admission = AdmissionPolicy::new([node_id(1)], None).unwrap();
    let service = make_service(
        2,
        admission.clone(),
        capacity(1),
        Arc::new(EchoHandler::new(calls.clone())),
        local_compliance(),
        audit.clone(),
        RemoteLimits::default(),
    );
    let transport = Arc::new(MockTransport::new(vec![service]));
    let mesh = cluster(
        1,
        ad(1),
        vec![(2, ad(2))],
        AdmissionPolicy::new([node_id(1), node_id(2)], None).unwrap(),
    );
    let client = make_client(mesh, None, transport);

    let completed = client
        .execute_bytes(header("req-1"), Bytes::from_static(b"hello"))
        .await
        .unwrap();
    assert_eq!(completed.node, node_id(2));
    assert!(!completed.local);
    assert_eq!(completed.output, b"HELLO");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let records = audit.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].request_id, "req-1");
    assert_eq!(records[0].requester, node_id(1));
    assert_eq!(records[0].executor, node_id(2));
    assert_eq!(records[0].step, StepKind::LiveTranscription);
    assert_eq!(records[0].models, vec![model()]);
    assert!(records[0].succeeded);
}

#[tokio::test]
async fn duplicate_request_id_runs_once_and_returns_same_result() {
    let calls = Arc::new(AtomicUsize::new(0));
    let audit = Arc::new(AuditLog::default());
    let admission = AdmissionPolicy::new([node_id(1)], None).unwrap();
    let service = make_service(
        2,
        admission,
        capacity(2),
        Arc::new(EchoHandler::new(calls.clone())),
        local_compliance(),
        audit.clone(),
        RemoteLimits::default(),
    );
    let transport = Arc::new(MockTransport::new(vec![service]));
    let mesh = cluster(
        1,
        ad(1),
        vec![(2, ad(2))],
        AdmissionPolicy::new([node_id(1), node_id(2)], None).unwrap(),
    );
    let client = make_client(mesh, None, transport);
    let request = batch_header("dup-1");
    let first = client
        .execute_bytes(request.clone(), Bytes::from_static(b"one"))
        .await
        .unwrap();
    let second = client
        .execute_bytes(request, Bytes::from_static(b"two"))
        .await
        .unwrap();
    assert_eq!(first.output, b"ONE");
    assert_eq!(second.output, b"ONE");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(audit.records().len(), 1);
}

#[tokio::test]
async fn concurrent_duplicate_request_id_waits_for_single_execution() {
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let audit = Arc::new(AuditLog::default());
    let admission = AdmissionPolicy::new([node_id(1)], None).unwrap();
    let service = make_service(
        2,
        admission,
        capacity(2),
        Arc::new(EchoHandler {
            calls: calls.clone(),
            gate: Some(gate.clone()),
            started: Some(started.clone()),
        }),
        local_compliance(),
        audit.clone(),
        RemoteLimits::default(),
    );
    let transport = Arc::new(MockTransport::new(vec![service]));
    let mesh = cluster(
        1,
        ad(1),
        vec![(2, ad(2))],
        AdmissionPolicy::new([node_id(1), node_id(2)], None).unwrap(),
    );
    let client = Arc::new(make_client(mesh, None, transport));
    let request = batch_header("dup-concurrent");
    let one = {
        let client = client.clone();
        let request = request.clone();
        tokio::spawn(async move {
            client
                .execute_bytes(request, Bytes::from_static(b"same"))
                .await
        })
    };
    started.notified().await;
    let two = {
        let client = client.clone();
        let request = request.clone();
        tokio::spawn(async move {
            client
                .execute_bytes(request, Bytes::from_static(b"same"))
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    gate.notify_waiters();
    let one = one.await.unwrap().unwrap();
    let two = two.await.unwrap().unwrap();
    assert_eq!(one.output, b"SAME");
    assert_eq!(two.output, b"SAME");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(audit.records().len(), 1);
}

#[tokio::test]
async fn refused_request_does_not_poison_request_id_for_retry() {
    let calls = Arc::new(AtomicUsize::new(0));
    let tracker = capacity(1);
    let held = tracker
        .try_acquire(WorkKind::Live, std::slice::from_ref(&model()))
        .unwrap();
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        tracker.clone(),
        Arc::new(EchoHandler::new(calls.clone())),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let request = header("retry-after-refusal");
    let refused = service
        .start(node_id(1), request.clone(), None, bytes_stream(b"data"))
        .await;
    assert!(matches!(
        refused,
        sap_cluster::RemoteCallStart::Refused {
            refusal: RemoteRefusal::NodeFull { .. },
            ..
        }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    drop(held);
    let accepted = service
        .start(node_id(1), request, None, bytes_stream(b"data"))
        .await;
    let sap_cluster::RemoteCallStart::Accepted { mut events, .. } = accepted else {
        panic!("expected accepted");
    };
    let mut output = Vec::new();
    while let Some(event) = events.recv().await {
        match event.unwrap() {
            RemoteServerEvent::Output(bytes) => output.extend_from_slice(&bytes),
            RemoteServerEvent::Completed(_) => break,
        }
    }
    assert_eq!(output, b"DATA");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn admission_checks_allowlist_shared_secret_and_proof_binding() {
    let allowlist = AdmissionPolicy::new([node_id(2)], None).unwrap();
    let service = make_service(
        2,
        allowlist,
        capacity(1),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    assert!(matches!(
        service.accept(node_id(1), header("a"), None).await,
        RemoteAccept::Refused(RemoteRefusal::Unauthorized { .. })
    ));

    let secret = AdmissionPolicy::new(Vec::new(), Some("cluster-secret".into())).unwrap();
    let service = make_service(
        2,
        secret.clone(),
        capacity(1),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let request = header("secret-1");
    assert!(matches!(
        service.accept(node_id(1), request.clone(), None).await,
        RemoteAccept::Refused(RemoteRefusal::Unauthorized { .. })
    ));
    assert!(matches!(
        service
            .accept(node_id(1), request.clone(), Some("deadbeef".into()))
            .await,
        RemoteAccept::Refused(RemoteRefusal::InvalidProof { .. })
    ));
    let wrong = remote_proof(&secret, &node_id(1), &header("other"));
    assert!(matches!(
        service.accept(node_id(1), request.clone(), wrong).await,
        RemoteAccept::Refused(RemoteRefusal::InvalidProof { .. })
    ));
    let proof = remote_proof(&secret, &node_id(1), &request);
    assert!(matches!(
        service.accept(node_id(1), request, proof).await,
        RemoteAccept::Accepted(_)
    ));
}

#[tokio::test]
async fn compliance_denial_refuses_before_capacity_and_audit() {
    let audit = Arc::new(AuditLog::default());
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        capacity(1),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        denying_compliance(),
        audit.clone(),
        RemoteLimits::default(),
    );
    assert!(matches!(
        service.accept(node_id(1), header("private"), None).await,
        RemoteAccept::Refused(RemoteRefusal::ComplianceDenied { .. })
    ));
    assert!(audit.records().is_empty());
}

#[tokio::test]
async fn input_output_and_concurrency_limits_are_enforced() {
    let audit = Arc::new(AuditLog::default());
    let admission = AdmissionPolicy::new([node_id(1)], None).unwrap();
    let limited = RemoteLimits {
        max_input_bytes: 4,
        max_output_bytes: 4,
        max_chunk_bytes: 8,
        ..RemoteLimits::default()
    };
    let input_service = make_service(
        2,
        admission.clone(),
        capacity(1),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        audit.clone(),
        limited.clone(),
    );
    let failure = collect_failure(
        input_service
            .start(
                node_id(1),
                batch_header("too-big-input"),
                None,
                bytes_stream(b"12345678"),
            )
            .await,
    )
    .await;
    assert!(matches!(
        failure,
        RemoteFailure::PayloadTooLarge { limit: 4 }
    ));

    let output_service = make_service(
        2,
        admission.clone(),
        capacity(1),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        audit.clone(),
        RemoteLimits {
            max_input_bytes: 100,
            ..limited.clone()
        },
    );
    let failure = collect_failure(
        output_service
            .start(
                node_id(1),
                batch_header("too-big-output"),
                None,
                bytes_stream(b"12345678"),
            )
            .await,
    )
    .await;
    assert!(matches!(
        failure,
        RemoteFailure::PayloadTooLarge { limit: 4 }
    ));

    let started = Arc::new(Notify::new());
    let pending_service = make_service(
        2,
        admission,
        capacity(2),
        Arc::new(PendingHandler {
            started: started.clone(),
        }),
        local_compliance(),
        audit,
        RemoteLimits {
            max_in_flight: 1,
            ..RemoteLimits::default()
        },
    );
    let first = pending_service
        .start(node_id(1), header("pending"), None, bytes_stream(b"x"))
        .await;
    assert!(matches!(
        first,
        sap_cluster::RemoteCallStart::Accepted { .. }
    ));
    started.notified().await;
    assert!(matches!(
        pending_service
            .accept(node_id(1), header("second"), None)
            .await,
        RemoteAccept::Refused(RemoteRefusal::Overloaded)
    ));
}

async fn collect_failure(start: sap_cluster::RemoteCallStart) -> RemoteFailure {
    let sap_cluster::RemoteCallStart::Accepted { mut events, .. } = start else {
        panic!("expected accepted");
    };
    loop {
        match events.recv().await {
            Some(Err(failure)) => return failure,
            Some(Ok(RemoteServerEvent::Output(_))) => {}
            Some(Ok(RemoteServerEvent::Completed(_))) => panic!("expected failure"),
            None => panic!("stream ended without failure"),
        }
    }
}

#[tokio::test]
async fn slow_output_consumer_backpressures_handler_with_bounded_channels() {
    let sent = Arc::new(AtomicUsize::new(0));
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        capacity(1),
        Arc::new(CountingHandler {
            sent: sent.clone(),
            chunks: 5,
        }),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits {
            channel_capacity: 1,
            ..RemoteLimits::default()
        },
    );
    let sap_cluster::RemoteCallStart::Accepted { mut events, .. } = service
        .start(node_id(1), header("backpressure"), None, bytes_stream(b"x"))
        .await
    else {
        panic!("expected accepted");
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        sent.load(Ordering::SeqCst) < 5,
        "handler was not backpressured by a slow consumer"
    );
    let mut chunks = Vec::new();
    while let Some(event) = events.recv().await {
        match event.unwrap() {
            RemoteServerEvent::Output(bytes) => chunks.push(bytes),
            RemoteServerEvent::Completed(_) => break,
        }
    }
    assert_eq!(chunks.len(), 5);
    assert_eq!(sent.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn client_prefers_local_copy_then_falls_back_when_full_or_missing() {
    let local_calls = Arc::new(AtomicUsize::new(0));
    let remote_calls = Arc::new(AtomicUsize::new(0));
    let local_tracker = capacity(1);
    let admission = AdmissionPolicy::new([node_id(1), node_id(2)], None).unwrap();
    let local_service = make_service(
        1,
        admission.clone(),
        local_tracker.clone(),
        Arc::new(EchoHandler::new(local_calls.clone())),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let remote_service = make_service(
        2,
        admission.clone(),
        capacity(5),
        Arc::new(EchoHandler::new(remote_calls.clone())),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let transport = Arc::new(MockTransport::new(vec![remote_service]));
    let mut local_ad = ad(1);
    local_ad.free_slots = free_slots(1);
    let mut remote_ad = ad(2);
    remote_ad.free_slots = free_slots(9);
    let mesh = cluster(1, local_ad.clone(), vec![(2, remote_ad)], admission.clone());
    let client = make_client(mesh.clone(), Some(local_service.clone()), transport.clone());

    let local = client
        .execute_bytes(header("local-first"), Bytes::from_static(b"a"))
        .await
        .unwrap();
    assert!(local.local);
    assert_eq!(local.node, node_id(1));
    assert_eq!(local_calls.load(Ordering::SeqCst), 1);
    assert_eq!(remote_calls.load(Ordering::SeqCst), 0);

    let held = local_tracker
        .try_acquire(WorkKind::Live, std::slice::from_ref(&model()))
        .unwrap();
    let remote = client
        .execute_bytes(header("local-full"), Bytes::from_static(b"b"))
        .await
        .unwrap();
    assert!(!remote.local);
    assert_eq!(remote.node, node_id(2));
    assert_eq!(remote_calls.load(Ordering::SeqCst), 1);
    drop(held);

    // A local service cannot take local preference when the local advertisement
    // does not hold the required model.
    let mut missing_ad = ad(1);
    missing_ad.loaded_models.clear();
    let mesh = cluster(1, missing_ad, vec![(2, ad(2))], admission);
    let client = make_client(mesh, Some(local_service), transport);
    let remote = client
        .execute_bytes(header("local-missing"), Bytes::from_static(b"c"))
        .await
        .unwrap();
    assert!(!remote.local);
    assert_eq!(remote.node, node_id(2));
}

#[tokio::test]
async fn client_retries_refusal_on_next_free_slot_node_and_reports_all_full() {
    let admission = AdmissionPolicy::new([node_id(1), node_id(2), node_id(3)], None).unwrap();
    let two_tracker = capacity(1);
    let held = two_tracker
        .try_acquire(WorkKind::Live, std::slice::from_ref(&model()))
        .unwrap();
    let service_two = make_service(
        2,
        admission.clone(),
        two_tracker,
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let service_three = make_service(
        3,
        admission.clone(),
        capacity(1),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let transport = Arc::new(MockTransport::new(vec![service_two, service_three]));
    let mut local_ad = ad(1);
    local_ad.loaded_models.clear();
    let mut two_ad = ad(2);
    two_ad.free_slots = free_slots(9);
    let mut three_ad = ad(3);
    three_ad.free_slots = free_slots(1);
    let mesh = cluster(
        1,
        local_ad,
        vec![(2, two_ad), (3, three_ad)],
        admission.clone(),
    );
    let client = make_client(mesh, None, transport.clone());
    let completed = client
        .execute_bytes(header("retry-full"), Bytes::from_static(b"x"))
        .await
        .unwrap();
    assert_eq!(completed.node, node_id(3));
    drop(held);

    // Both nodes full now.
    let full_admission = AdmissionPolicy::new([node_id(1)], None).unwrap();
    let full_two = make_service(
        2,
        full_admission.clone(),
        capacity(0),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let full_three = make_service(
        3,
        full_admission,
        capacity(0),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let transport = Arc::new(MockTransport::new(vec![full_two, full_three]));
    let mut local_ad = ad(1);
    local_ad.loaded_models.clear();
    let mesh = cluster(
        1,
        local_ad,
        vec![(2, ad(2)), (3, ad(3))],
        AdmissionPolicy::new([node_id(1), node_id(2), node_id(3)], None).unwrap(),
    );
    let client = make_client(mesh, None, transport);
    let error = client
        .execute_bytes(header("all-full"), Bytes::from_static(b"x"))
        .await
        .unwrap_err();
    assert!(matches!(error, ClusterError::AllNodesFull(id) if id == "all-full"));
}

#[tokio::test]
async fn client_timeout_retries_next_node_with_same_request_id() {
    let admission = AdmissionPolicy::new([node_id(1), node_id(2), node_id(3)], None).unwrap();
    let audit = Arc::new(AuditLog::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let service_two = make_service(
        2,
        admission.clone(),
        capacity(1),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let service_three = make_service(
        3,
        admission,
        capacity(1),
        Arc::new(EchoHandler::new(calls.clone())),
        local_compliance(),
        audit.clone(),
        RemoteLimits::default(),
    );
    let transport = Arc::new(MockTransport::new(vec![service_two, service_three]));
    transport.hang(node_id(2));
    let mut local_ad = ad(1);
    local_ad.loaded_models.clear();
    let mut two_ad = ad(2);
    two_ad.free_slots = free_slots(9);
    let mut three_ad = ad(3);
    three_ad.free_slots = free_slots(1);
    let mesh = cluster(
        1,
        local_ad,
        vec![(2, two_ad), (3, three_ad)],
        AdmissionPolicy::new([node_id(1), node_id(2), node_id(3)], None).unwrap(),
    );
    let client = make_client(mesh, None, transport);
    let completed = client
        .execute_bytes(header("timeout-retry"), Bytes::from_static(b"x"))
        .await
        .unwrap();
    assert_eq!(completed.node, node_id(3));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(audit.records()[0].request_id, "timeout-retry");
    assert_eq!(audit.records()[0].executor, node_id(3));
}

#[tokio::test]
async fn client_stream_refusal_preserves_input_and_streams_live_chunks() {
    let admission = AdmissionPolicy::new([node_id(1), node_id(2), node_id(3)], None).unwrap();
    let full_two = make_service(
        2,
        admission.clone(),
        capacity(0),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let service_three = make_service(
        3,
        admission,
        capacity(1),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let transport = Arc::new(MockTransport::new(vec![full_two, service_three]));
    let mut local_ad = ad(1);
    local_ad.loaded_models.clear();
    let mut two_ad = ad(2);
    two_ad.free_slots = free_slots(9);
    let mut three_ad = ad(3);
    three_ad.free_slots = free_slots(1);
    let mesh = cluster(
        1,
        local_ad,
        vec![(2, two_ad), (3, three_ad)],
        AdmissionPolicy::new([node_id(1), node_id(2), node_id(3)], None).unwrap(),
    );
    let client = make_client(mesh, None, transport);
    let (tx, rx) = mpsc::channel::<Result<Bytes, ClusterError>>(4);
    let input: RemoteInputStream = {
        let stream = stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        Box::pin(stream)
    };
    let mut execution = client.execute_stream(header("live"), input).await.unwrap();
    assert_eq!(execution.node, node_id(3));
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
    let mut output = Vec::from(&first[..]);
    output.extend_from_slice(&second);
    let completion = loop {
        match execution.recv().await.unwrap().unwrap() {
            RemoteServerEvent::Output(bytes) => output.extend_from_slice(&bytes),
            RemoteServerEvent::Completed(completion) => break completion,
        }
    };
    assert_eq!(output, b"ONETWO");
    assert_eq!(completion.executor, node_id(3));
}

#[tokio::test]
async fn server_execution_timeout_reports_failure() {
    let started = Arc::new(Notify::new());
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        capacity(1),
        Arc::new(PendingHandler {
            started: started.clone(),
        }),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits {
            request_timeout: Duration::from_millis(50),
            live_timeout: Duration::from_millis(50),
            ..RemoteLimits::default()
        },
    );
    let start = service
        .start(node_id(1), header("slow"), None, bytes_stream(b"x"))
        .await;
    let failure = collect_failure(start).await;
    assert_eq!(failure, RemoteFailure::Timeout);
}

#[test]
fn request_header_serialization_does_not_contain_audio_or_transcript_fields() {
    let value = serde_json::to_value(header("gossip-check")).unwrap();
    let keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
    assert!(keys.contains(&"request_id".to_owned()));
    assert!(
        !keys
            .iter()
            .any(|key| key.contains("audio") || key.contains("transcript"))
    );
    // Compile-time check that output sender is usable outside the crate.
    fn _assert_types(_: Pin<Box<dyn Stream<Item = Result<Bytes, ClusterError>> + Send>>) {}
}

async fn collect_start(
    start: sap_cluster::RemoteCallStart,
) -> (Vec<u8>, sap_cluster::RemoteCompletion) {
    let sap_cluster::RemoteCallStart::Accepted { mut events, .. } = start else {
        panic!("expected accepted");
    };
    let mut output = Vec::new();
    loop {
        match events
            .recv()
            .await
            .expect("event stream ended")
            .expect("event failed")
        {
            RemoteServerEvent::Output(bytes) => output.extend_from_slice(&bytes),
            RemoteServerEvent::Completed(completion) => return (output, completion),
        }
    }
}

async fn wait_until<F>(timeout: Duration, mut condition: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if condition() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    condition()
}

#[tokio::test]
async fn dedup_is_scoped_by_requester_and_rejects_header_mismatch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let audit = Arc::new(AuditLog::default());
    let admission = AdmissionPolicy::new([node_id(1), node_id(3)], None).unwrap();
    let service = make_service(
        2,
        admission,
        capacity(3),
        Arc::new(EchoHandler::new(calls.clone())),
        local_compliance(),
        audit.clone(),
        RemoteLimits::default(),
    );
    let request = batch_header("shared-id");
    let (one, _) = collect_start(
        service
            .start(node_id(1), request.clone(), None, bytes_stream(b"one"))
            .await,
    )
    .await;
    let (three, _) = collect_start(
        service
            .start(node_id(3), request.clone(), None, bytes_stream(b"two"))
            .await,
    )
    .await;
    assert_eq!(one, b"ONE");
    assert_eq!(three, b"TWO");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let records = audit.records();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].requester, node_id(1));
    assert_eq!(records[1].requester, node_id(3));

    let mut mismatch = request.clone();
    mismatch.compliance = RemoteCompliance::for_level(ComplianceLevel::Open);
    assert!(matches!(
        service.accept(node_id(1), mismatch, None).await,
        RemoteAccept::Refused(RemoteRefusal::RequestConflict { .. })
    ));

    let RemoteAccept::Accepted(cached) = service.accept(node_id(1), request, None).await else {
        panic!("expected cached accept");
    };
    assert_eq!(cached.requester(), &node_id(1));
    assert_eq!(cached.executor(), &node_id(2));
}

#[tokio::test]
async fn dedup_cache_respects_byte_budget_and_evicts_old_outputs() {
    let calls = Arc::new(AtomicUsize::new(0));
    let admission = AdmissionPolicy::new([node_id(1)], None).unwrap();
    let service = make_service(
        2,
        admission.clone(),
        capacity(5),
        Arc::new(EchoHandler::new(calls.clone())),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits {
            max_output_bytes: 64,
            max_cached_bytes: 8,
            max_dedup_entries: 10,
            ..RemoteLimits::default()
        },
    );
    let large = batch_header("large");
    let (first, _) = collect_start(
        service
            .start(
                node_id(1),
                large.clone(),
                None,
                bytes_stream(b"1234567890abcdef"),
            )
            .await,
    )
    .await;
    let (second, _) = collect_start(
        service
            .start(node_id(1), large, None, bytes_stream(b"1234567890abcdef"))
            .await,
    )
    .await;
    assert_eq!(first, b"1234567890ABCDEF");
    assert_eq!(second, b"1234567890ABCDEF");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "output larger than the cache byte budget must not be cached"
    );

    let calls = Arc::new(AtomicUsize::new(0));
    let service = make_service(
        2,
        admission,
        capacity(5),
        Arc::new(EchoHandler::new(calls.clone())),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits {
            max_output_bytes: 8,
            max_cached_bytes: 8,
            max_dedup_entries: 10,
            ..RemoteLimits::default()
        },
    );
    for id in ["one", "two", "three"] {
        collect_start(
            service
                .start(node_id(1), batch_header(id), None, bytes_stream(b"1234"))
                .await,
        )
        .await;
    }
    collect_start(
        service
            .start(node_id(1), batch_header("one"), None, bytes_stream(b"1234"))
            .await,
    )
    .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        4,
        "oldest cached output should be evicted when the byte budget is exceeded"
    );
}

#[tokio::test]
async fn transport_open_errors_fail_over_for_bytes_and_streams() {
    let admission = AdmissionPolicy::new([node_id(1), node_id(2), node_id(3)], None).unwrap();
    let service_two = make_service(
        2,
        admission.clone(),
        capacity(1),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let service_three = make_service(
        3,
        admission,
        capacity(1),
        Arc::new(EchoHandler::new(calls.clone())),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let transport = Arc::new(MockTransport::new(vec![service_two, service_three]));
    transport.fail(node_id(2), "connect failed");
    let mut local_ad = ad(1);
    local_ad.loaded_models.clear();
    let mut two_ad = ad(2);
    two_ad.free_slots = free_slots(9);
    let mut three_ad = ad(3);
    three_ad.free_slots = free_slots(1);
    let mesh = cluster(
        1,
        local_ad,
        vec![(2, two_ad), (3, three_ad)],
        AdmissionPolicy::new([node_id(1), node_id(2), node_id(3)], None).unwrap(),
    );
    let client = make_client(mesh, None, transport);
    let completed = client
        .execute_bytes(batch_header("open-error-bytes"), Bytes::from_static(b"x"))
        .await
        .unwrap();
    assert_eq!(completed.node, node_id(3));
    assert_eq!(completed.output, b"X");
    let stream = client
        .execute_stream(batch_header("open-error-stream"), bytes_stream_stream(b"y"))
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(stream.node, node_id(3));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

fn bytes_stream_stream(bytes: &'static [u8]) -> RemoteInputStream {
    Box::pin(stream::once(async move { Ok(Bytes::from_static(bytes)) }))
}

#[tokio::test]
async fn post_acceptance_timeout_and_cached_failure_are_not_retried() {
    let started = Arc::new(Notify::new());
    let audit_two = Arc::new(AuditLog::default());
    let audit_three = Arc::new(AuditLog::default());
    let service_two = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        capacity(1),
        Arc::new(PendingHandler {
            started: started.clone(),
        }),
        local_compliance(),
        audit_two.clone(),
        RemoteLimits {
            request_timeout: Duration::from_millis(50),
            live_timeout: Duration::from_millis(50),
            ..RemoteLimits::default()
        },
    );
    let calls_three = Arc::new(AtomicUsize::new(0));
    let service_three = make_service(
        3,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        capacity(1),
        Arc::new(EchoHandler::new(calls_three.clone())),
        local_compliance(),
        audit_three.clone(),
        RemoteLimits::default(),
    );
    let transport = Arc::new(MockTransport::new(vec![service_two, service_three]));
    let mut local_ad = ad(1);
    local_ad.loaded_models.clear();
    let mut two_ad = ad(2);
    two_ad.free_slots = free_slots(9);
    let mut three_ad = ad(3);
    three_ad.free_slots = free_slots(1);
    let mesh = cluster(
        1,
        local_ad,
        vec![(2, two_ad), (3, three_ad)],
        AdmissionPolicy::new([node_id(1), node_id(2), node_id(3)], None).unwrap(),
    );
    let client = make_client(mesh, None, transport);
    let request = batch_header("timeout-no-retry");
    for attempt in 0..2 {
        let error = client
            .execute_bytes(request.clone(), Bytes::from_static(b"x"))
            .await
            .unwrap_err();
        assert!(
            matches!(
                &error,
                ClusterError::RemoteFailed {
                    node,
                    failure: RemoteFailure::Timeout,
                } if node == &node_id(2)
            ),
            "attempt {attempt}: {error:?}"
        );
    }
    assert_eq!(
        calls_three.load(Ordering::SeqCst),
        0,
        "a post-acceptance timeout or cached failure must not run on another candidate"
    );
    assert_eq!(audit_two.records().len(), 1);
    assert!(audit_three.records().is_empty());
}

#[tokio::test]
async fn slow_audit_releases_capacity_and_in_flight_permit_first() {
    let tracker = capacity(1);
    let audit = Arc::new(GatedAudit {
        records: Mutex::new(Vec::new()),
        started: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
    });
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        tracker.clone(),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        audit.clone(),
        RemoteLimits {
            max_in_flight: 1,
            ..RemoteLimits::default()
        },
    );
    let first = service
        .start(
            node_id(1),
            batch_header("slow-audit"),
            None,
            bytes_stream(b"hi"),
        )
        .await;
    audit.started.notified().await;
    assert_eq!(
        tracker.free_slots()[&model()][&WorkKind::Recording],
        1,
        "capacity must be released before the audit sink finishes"
    );
    let second = service
        .accept(node_id(1), batch_header("after-audit"), None)
        .await;
    assert!(
        matches!(second, RemoteAccept::Accepted(_)),
        "in-flight permit must also be released before audit finishes"
    );
    drop(second);
    audit.release.notify_waiters();
    let (output, _) = collect_start(first).await;
    assert_eq!(output, b"HI");
}

#[tokio::test]
async fn dropping_execution_cancels_handler_and_releases_capacity() {
    let tracker = capacity(1);
    let started = Arc::new(Notify::new());
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        tracker.clone(),
        Arc::new(PendingHandler {
            started: started.clone(),
        }),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits {
            max_in_flight: 1,
            ..RemoteLimits::default()
        },
    );
    let start = service
        .start(
            node_id(1),
            batch_header("cancel-me"),
            None,
            bytes_stream(b"x"),
        )
        .await;
    let sap_cluster::RemoteCallStart::Accepted { events, .. } = start else {
        panic!("expected accepted");
    };
    started.notified().await;
    assert_eq!(tracker.free_slots()[&model()][&WorkKind::Recording], 0);
    drop(events);
    assert!(
        wait_until(Duration::from_secs(1), || {
            tracker.free_slots()[&model()][&WorkKind::Recording] == 1
        })
        .await,
        "dropping the event stream did not cancel execution and release capacity"
    );
    assert!(matches!(
        service
            .accept(node_id(1), batch_header("after-cancel"), None)
            .await,
        RemoteAccept::Accepted(_)
    ));
}

#[tokio::test]
async fn live_idle_timeout_resets_on_activity_and_expires_when_idle() {
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        capacity(1),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits {
            live_timeout: Duration::from_millis(100),
            request_timeout: Duration::from_secs(1),
            channel_capacity: 16,
            ..RemoteLimits::default()
        },
    );
    let (tx, rx) = mpsc::channel::<Result<Bytes, ClusterError>>(4);
    let input: RemoteInputStream = Box::pin(stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }));
    let started = tokio::time::Instant::now();
    let sap_cluster::RemoteCallStart::Accepted { mut events, .. } = service
        .start(node_id(1), header("live-idle-reset"), None, input)
        .await
    else {
        panic!("expected accepted");
    };
    for _ in 0..5 {
        tx.send(Ok(Bytes::from_static(b"ab"))).await.unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    drop(tx);
    let mut output = Vec::new();
    while let Ok(RemoteServerEvent::Output(bytes)) = events.recv().await.unwrap() {
        output.extend_from_slice(&bytes);
    }
    assert!(started.elapsed() > Duration::from_millis(100));
    assert_eq!(output, b"ABABABABAB");

    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        capacity(1),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits {
            live_timeout: Duration::from_millis(50),
            ..RemoteLimits::default()
        },
    );
    let (_tx, rx) = mpsc::channel::<Result<Bytes, ClusterError>>(1);
    let input: RemoteInputStream = Box::pin(stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }));
    let start = service
        .start(node_id(1), header("live-idle-expire"), None, input)
        .await;
    let failure = tokio::time::timeout(Duration::from_secs(1), collect_failure(start))
        .await
        .expect("idle timeout did not fire");
    assert_eq!(failure, RemoteFailure::Timeout);
}

#[tokio::test]
async fn live_stream_exceeds_batch_output_limit_without_client_buffering() {
    let admission = AdmissionPolicy::new([node_id(1), node_id(2)], None).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let service = make_service(
        2,
        admission.clone(),
        capacity(1),
        Arc::new(EchoHandler::new(calls.clone())),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits {
            max_output_bytes: 4,
            live_timeout: Duration::from_secs(1),
            ..RemoteLimits::default()
        },
    );
    let transport = Arc::new(MockTransport::new(vec![service]));
    let mut local_ad = ad(1);
    local_ad.loaded_models.clear();
    let mesh = cluster(1, local_ad, vec![(2, ad(2))], admission);
    let client = make_client(mesh, None, transport);
    let (tx, rx) = mpsc::channel::<Result<Bytes, ClusterError>>(4);
    let input: RemoteInputStream = Box::pin(stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }));
    let sender = tokio::spawn(async move {
        for _ in 0..10 {
            tx.send(Ok(Bytes::from_static(b"abcd"))).await.unwrap();
        }
    });
    let mut execution = client
        .execute_stream(header("long-live"), input)
        .await
        .unwrap();
    let mut streamed = Vec::new();
    for _ in 0..10 {
        match execution.recv().await.unwrap().unwrap() {
            RemoteServerEvent::Output(bytes) => streamed.extend_from_slice(&bytes),
            other => panic!("expected streamed output, got {other:?}"),
        }
    }
    let completed = execution.collect().await.unwrap();
    assert_eq!(
        streamed.len(),
        40,
        "live output exceeded batch max_output_bytes"
    );
    assert!(
        completed.output.is_empty(),
        "recv must not retain streamed output for later collect"
    );
    assert_eq!(completed.node, node_id(2));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    sender.await.unwrap();
}

#[tokio::test]
async fn request_validation_rejects_empty_models_and_invalid_work_kind_mapping() {
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        capacity(2),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let mut empty = batch_header("empty-models");
    empty.required_models.clear();
    assert!(matches!(
        service.accept(node_id(1), empty, None).await,
        RemoteAccept::Refused(RemoteRefusal::InvalidRequest { .. })
    ));
    let mut live_batch = header("live-recording");
    live_batch.work_kind = WorkKind::Recording;
    assert!(matches!(
        service.accept(node_id(1), live_batch, None).await,
        RemoteAccept::Refused(RemoteRefusal::InvalidRequest { .. })
    ));
    let mut batch_live = batch_header("batch-live");
    batch_live.work_kind = WorkKind::Live;
    assert!(matches!(
        service.accept(node_id(1), batch_live, None).await,
        RemoteAccept::Refused(RemoteRefusal::InvalidRequest { .. })
    ));
}

#[tokio::test]
async fn overall_request_deadline_bounds_candidate_retries() {
    let admission = AdmissionPolicy::new([node_id(1), node_id(2), node_id(3)], None).unwrap();
    let service_two = make_service(
        2,
        admission.clone(),
        capacity(1),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let service_three = make_service(
        3,
        admission,
        capacity(1),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits::default(),
    );
    let transport = Arc::new(MockTransport::new(vec![service_two, service_three]));
    transport.hang(node_id(2));
    transport.hang(node_id(3));
    let mut local_ad = ad(1);
    local_ad.loaded_models.clear();
    let mesh = cluster(
        1,
        local_ad,
        vec![(2, ad(2)), (3, ad(3))],
        AdmissionPolicy::new([node_id(1), node_id(2), node_id(3)], None).unwrap(),
    );
    let client = RemoteClient::new(
        mesh,
        None,
        Some(transport),
        RemoteClientConfig {
            request_timeout: Duration::from_millis(120),
            live_timeout: Duration::from_millis(120),
            max_output_bytes: 1024,
        },
    );
    let started = tokio::time::Instant::now();
    let error = client
        .execute_bytes(batch_header("overall-deadline"), Bytes::from_static(b"x"))
        .await
        .unwrap_err();
    let elapsed = started.elapsed();
    assert!(matches!(error, ClusterError::RemoteTimeout { .. }));
    assert!(
        elapsed < Duration::from_millis(230),
        "retries exceeded the overall deadline: {elapsed:?}"
    );
}

#[tokio::test]
async fn blocked_final_send_releases_capacity_before_delivery_finishes() {
    let tracker = capacity(1);
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        tracker.clone(),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits {
            max_in_flight: 1,
            channel_capacity: 1,
            ..RemoteLimits::default()
        },
    );
    let first = service
        .start(
            node_id(1),
            batch_header("blocked-final"),
            None,
            bytes_stream(b"hi"),
        )
        .await;
    let sap_cluster::RemoteCallStart::Accepted { events, .. } = first else {
        panic!("expected accepted");
    };
    assert!(
        wait_until(Duration::from_secs(1), || {
            tracker.free_slots()[&model()][&WorkKind::Recording] == 1
        })
        .await,
        "capacity stayed held while the final event waited for a slow client"
    );
    let second = service
        .accept(node_id(1), batch_header("after-final"), None)
        .await;
    assert!(
        matches!(second, RemoteAccept::Accepted(_)),
        "in-flight permit stayed held across final event delivery"
    );
    drop(second);
    drop(events);
}

struct BurstHandler {
    chunks: usize,
}

#[async_trait]
impl StepHandler for BurstHandler {
    async fn execute(
        &self,
        _header: RemoteRequestHeader,
        _input: RemoteInputStream,
        mut output: RemoteOutput,
    ) -> Result<(), ClusterError> {
        for index in 0..self.chunks {
            output.send(Bytes::from(format!("chunk-{index}"))).await?;
        }
        Ok(())
    }
}

#[tokio::test]
async fn slow_live_consumer_times_out_pending_output_and_releases_capacity() {
    let tracker = capacity(1);
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        tracker.clone(),
        Arc::new(EchoHandler::new(Arc::new(AtomicUsize::new(0)))),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits {
            live_timeout: Duration::from_millis(80),
            request_timeout: Duration::from_secs(1),
            channel_capacity: 1,
            max_in_flight: 1,
            finalize_timeout: Duration::from_millis(100),
            ..RemoteLimits::default()
        },
    );
    let (tx, rx) = mpsc::channel::<Result<Bytes, ClusterError>>(4);
    let input: RemoteInputStream = Box::pin(stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }));
    let start = service
        .start(node_id(1), header("slow-live"), None, input)
        .await;
    let sap_cluster::RemoteCallStart::Accepted { events, .. } = start else {
        panic!("expected accepted");
    };
    tx.send(Ok(Bytes::from_static(b"ab"))).await.unwrap();
    tx.send(Ok(Bytes::from_static(b"cd"))).await.unwrap();
    assert!(
        wait_until(Duration::from_secs(1), || {
            tracker.free_slots()[&model()][&WorkKind::Live] == 1
        })
        .await,
        "slow live consumer pinned capacity past the idle timeout"
    );
    assert!(
        matches!(
            service
                .accept(node_id(1), batch_header("after-slow-live"), None)
                .await,
            RemoteAccept::Accepted(_)
        ),
        "slow live consumer left the in-flight permit held"
    );
    drop(events);
    drop(tx);
}

#[tokio::test]
async fn live_delivery_resets_idle_timeout_during_slow_drain() {
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        capacity(1),
        Arc::new(BurstHandler { chunks: 5 }),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits {
            live_timeout: Duration::from_millis(120),
            channel_capacity: 1,
            ..RemoteLimits::default()
        },
    );
    let start = service
        .start(
            node_id(1),
            header("live-slow-drain"),
            None,
            Box::pin(stream::pending()),
        )
        .await;
    let sap_cluster::RemoteCallStart::Accepted { mut events, .. } = start else {
        panic!("expected accepted");
    };
    let started = tokio::time::Instant::now();
    let mut received = 0;
    while received < 5 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let event = tokio::time::timeout(Duration::from_secs(1), events.recv())
            .await
            .expect("slow drain stalled")
            .expect("event stream ended")
            .expect("slow drain failed");
        match event {
            RemoteServerEvent::Output(_) => received += 1,
            RemoteServerEvent::Completed(_) => panic!("completed before all chunks"),
        }
    }
    let completed = tokio::time::timeout(Duration::from_secs(1), events.recv())
        .await
        .expect("completion stalled")
        .expect("event stream ended")
        .expect("completion failed");
    assert!(matches!(completed, RemoteServerEvent::Completed(_)));
    assert!(started.elapsed() > Duration::from_millis(120));
}

#[tokio::test]
async fn client_cancellation_is_not_cached_for_retry() {
    let calls = Arc::new(AtomicUsize::new(0));
    let audit = Arc::new(AuditLog::default());
    let tracker = capacity(1);
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        tracker.clone(),
        Arc::new(EchoHandler::new(calls.clone())),
        local_compliance(),
        audit.clone(),
        RemoteLimits {
            max_in_flight: 1,
            ..RemoteLimits::default()
        },
    );
    let first = service
        .start(
            node_id(1),
            batch_header("cancel-retry"),
            None,
            Box::pin(stream::pending()),
        )
        .await;
    let sap_cluster::RemoteCallStart::Accepted { events, .. } = first else {
        panic!("expected accepted");
    };
    assert!(
        wait_until(Duration::from_secs(1), || {
            calls.load(Ordering::SeqCst) == 1
        })
        .await,
        "handler did not start"
    );
    drop(events);
    assert!(
        wait_until(Duration::from_secs(1), || {
            tracker.free_slots()[&model()][&WorkKind::Recording] == 1
        })
        .await,
        "cancelled request did not release capacity"
    );
    let retried = tokio::time::timeout(
        Duration::from_secs(1),
        service.start(
            node_id(1),
            batch_header("cancel-retry"),
            None,
            bytes_stream(b"ok"),
        ),
    )
    .await
    .expect("retry after cancellation waited on cached failure");
    let (output, _) = collect_start(retried).await;
    assert_eq!(output, b"OK");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let records = audit.records();
    assert_eq!(records.len(), 2);
    assert!(!records[0].succeeded);
    assert!(records[0].error.as_deref().unwrap_or("").contains("cancel"));
    assert!(records[1].succeeded);
}

#[tokio::test]
async fn cached_replay_uses_in_flight_permit_and_finalize_timeout() {
    let calls = Arc::new(AtomicUsize::new(0));
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        capacity(1),
        Arc::new(EchoHandler::new(calls.clone())),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits {
            max_in_flight: 1,
            channel_capacity: 1,
            finalize_timeout: Duration::from_millis(50),
            ..RemoteLimits::default()
        },
    );
    let (output, _) = collect_start(
        service
            .start(
                node_id(1),
                batch_header("cached-slow"),
                None,
                bytes_stream(b"hi"),
            )
            .await,
    )
    .await;
    assert_eq!(output, b"HI");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let second = service
        .start(
            node_id(1),
            batch_header("cached-slow"),
            None,
            bytes_stream(b"ignored"),
        )
        .await;
    let sap_cluster::RemoteCallStart::Accepted { events, .. } = second else {
        panic!("expected cached accept");
    };
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(matches!(
        service
            .accept(node_id(1), batch_header("while-cached"), None)
            .await,
        RemoteAccept::Refused(RemoteRefusal::Overloaded)
    ));
    tokio::time::sleep(Duration::from_millis(120)).await;
    let after = service
        .accept(node_id(1), batch_header("after-cached-timeout"), None)
        .await;
    assert!(
        matches!(after, RemoteAccept::Accepted(_)),
        "cached replay did not honor finalize_timeout and release its in-flight permit"
    );
    drop(after);
    drop(events);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cancellation_abandons_dedup_before_blocked_audit() {
    let calls = Arc::new(AtomicUsize::new(0));
    let audit = Arc::new(GatedAudit {
        records: Mutex::new(Vec::new()),
        started: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
    });
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        capacity(1),
        Arc::new(EchoHandler::new(calls.clone())),
        local_compliance(),
        audit.clone(),
        RemoteLimits::default(),
    );
    let first = service
        .start(
            node_id(1),
            batch_header("cancel-audit"),
            None,
            Box::pin(stream::pending()),
        )
        .await;
    let sap_cluster::RemoteCallStart::Accepted { events, .. } = first else {
        panic!("expected accepted");
    };
    assert!(
        wait_until(Duration::from_secs(1), || {
            calls.load(Ordering::SeqCst) == 1
        })
        .await,
        "handler did not start"
    );
    drop(events);
    tokio::time::timeout(Duration::from_secs(1), audit.started.notified())
        .await
        .expect("cancellation did not reach audit");
    let accepted = tokio::time::timeout(
        Duration::from_millis(300),
        service.accept(node_id(1), batch_header("cancel-audit"), None),
    )
    .await
    .expect("retry waited on the blocked audit instead of an abandoned reservation");
    assert!(matches!(accepted, RemoteAccept::Accepted(_)));
    drop(accepted);
    audit.release.notify_waiters();
    assert!(
        wait_until(Duration::from_secs(1), || {
            audit.records.lock().unwrap().len() == 1
        })
        .await
    );
}

#[tokio::test]
async fn cached_replay_uses_one_overall_finalize_deadline() {
    let service = make_service(
        2,
        AdmissionPolicy::new([node_id(1)], None).unwrap(),
        capacity(1),
        Arc::new(BurstHandler { chunks: 4 }),
        local_compliance(),
        Arc::new(AuditLog::default()),
        RemoteLimits {
            max_in_flight: 1,
            channel_capacity: 1,
            finalize_timeout: Duration::from_millis(80),
            ..RemoteLimits::default()
        },
    );
    let (output, _) = collect_start(
        service
            .start(
                node_id(1),
                batch_header("cached-overall"),
                None,
                bytes_stream(b""),
            )
            .await,
    )
    .await;
    assert_eq!(output, b"chunk-0chunk-1chunk-2chunk-3");

    let second = service
        .start(
            node_id(1),
            batch_header("cached-overall"),
            None,
            bytes_stream(b""),
        )
        .await;
    let sap_cluster::RemoteCallStart::Accepted { mut events, .. } = second else {
        panic!("expected cached accept");
    };
    let started = tokio::time::Instant::now();
    let mut received = 0;
    let mut completed = false;
    loop {
        tokio::time::sleep(Duration::from_millis(30)).await;
        match tokio::time::timeout(Duration::from_millis(100), events.recv()).await {
            Ok(Some(Ok(RemoteServerEvent::Output(_)))) => received += 1,
            Ok(Some(Ok(RemoteServerEvent::Completed(_)))) => {
                completed = true;
                break;
            }
            Ok(Some(Err(_))) => break,
            Ok(None) => break,
            Err(_) => break,
        }
    }
    assert!(
        !completed,
        "cached replay accumulated per-chunk timeouts past one overall deadline"
    );
    assert!(received < 4, "cached replay delivered every chunk slowly");
    assert!(started.elapsed() < Duration::from_millis(250));
}
