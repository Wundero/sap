use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use sap_cluster::{
    AdmissionPolicy, ClusterError, ClusterOptions, ClusterRelayMode, ForwardFrame, ForwardHandler,
    ForwardIo, ForwardKind, ForwardLimits, ForwardRefusal, ForwardRequestHeader, ForwardRuntime,
    Hardware, PeerDiscovery, StaticDiscovery, start_cluster,
};

struct EchoForward {
    seen: Arc<Mutex<Vec<(sap_cluster::NodeId, ForwardRequestHeader)>>>,
    runs: Arc<Mutex<usize>>,
    refuse: Option<ForwardRefusal>,
}

#[async_trait]
impl ForwardHandler for EchoForward {
    async fn accept(
        &self,
        requester: &sap_cluster::NodeId,
        header: &ForwardRequestHeader,
    ) -> Result<(), ForwardRefusal> {
        self.seen
            .lock()
            .unwrap()
            .push((requester.clone(), header.clone()));
        if let Some(refusal) = &self.refuse {
            return Err(refusal.clone());
        }
        Ok(())
    }

    async fn run(
        &self,
        _requester: sap_cluster::NodeId,
        _header: ForwardRequestHeader,
        mut io: ForwardIo,
    ) -> Result<(), ClusterError> {
        *self.runs.lock().unwrap() += 1;
        while let Some(frame) = io.receiver.recv().await {
            match frame? {
                ForwardFrame::Text(text) => {
                    io.sender
                        .send(ForwardFrame::Text(format!("echo:{text}")))
                        .await?;
                }
                ForwardFrame::Binary(bytes) => {
                    io.sender.send(ForwardFrame::Binary(bytes)).await?;
                }
                ForwardFrame::Close { .. } => {
                    io.sender
                        .send(ForwardFrame::Close {
                            code: Some(1000),
                            reason: String::new(),
                        })
                        .await?;
                    break;
                }
                ForwardFrame::Ping(bytes) => {
                    io.sender.send(ForwardFrame::Pong(bytes)).await?;
                }
                ForwardFrame::Pong(_) => {}
            }
        }
        Ok(())
    }
}

fn options(secret: &str, seeds: Vec<String>, forward: Option<ForwardRuntime>) -> ClusterOptions {
    let discovery: Arc<dyn PeerDiscovery> = Arc::new(StaticDiscovery::default());
    let mut options = ClusterOptions::new(
        "sap-forward-iroh-test",
        AdmissionPolicy::new(Vec::new(), Some(secret.into())).unwrap(),
        discovery,
    );
    options.seeds = seeds;
    options.hardware = Hardware {
        cpu_cores: 4,
        memory_mb: 4_096,
        gpus: Vec::new(),
    };
    options.heartbeat_interval = Duration::from_millis(50);
    options.discovery_interval = Duration::from_millis(100);
    options.peer_timeout = Duration::from_millis(1_000);
    options.relay_mode = ClusterRelayMode::Disabled;
    options.bind_addr = Some("127.0.0.1:0".parse().unwrap());
    options.forward = forward;
    options
}

fn runtime<H: ForwardHandler + 'static>(handler: H, limits: ForwardLimits) -> ForwardRuntime {
    ForwardRuntime {
        handler: Arc::new(handler),
        limits,
    }
}

fn header(request_id: &str) -> ForwardRequestHeader {
    ForwardRequestHeader {
        request_id: request_id.to_owned(),
        kind: ForwardKind::SessionStream,
        tenant_id: "tenant-1".into(),
        app_id: "app-1".into(),
        resource_id: "resource-1".into(),
        after: 7,
        expires_at_ms: None,
        user_ref: Some("user-1".into()),
    }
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
async fn forward_relays_text_binary_and_close_with_requester_identity() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let runs = Arc::new(Mutex::new(0));
    let owner = start_cluster(options(
        "cluster-secret",
        Vec::new(),
        Some(runtime(
            EchoForward {
                seen: seen.clone(),
                runs: runs.clone(),
                refuse: None,
            },
            ForwardLimits::default(),
        )),
    ))
    .await
    .unwrap();
    let seed = owner.direct_seed().unwrap();
    let gateway = start_cluster(options("cluster-secret", vec![seed], None))
        .await
        .unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || {
            gateway.state().healthy_nodes(sap_cluster::unix_ms()).len() == 2
        })
        .await
    );

    let request = header("forward-1");
    let connection = gateway
        .forward_to(&owner.node_id(), request.clone())
        .await
        .unwrap();
    let sender = connection.sender();
    sender
        .send(ForwardFrame::Text("hello".into()))
        .await
        .unwrap();
    sender
        .send(ForwardFrame::Binary(Bytes::from_static(b"\x00\x01")))
        .await
        .unwrap();
    sender
        .send(ForwardFrame::Close {
            code: Some(1000),
            reason: "done".into(),
        })
        .await
        .unwrap();
    let mut connection = connection;
    let mut received = Vec::new();
    while let Some(frame) = connection.recv().await {
        let frame = frame.unwrap();
        let done = matches!(frame, ForwardFrame::Close { .. });
        received.push(frame);
        if done {
            break;
        }
    }
    assert_eq!(
        received,
        vec![
            ForwardFrame::Text("echo:hello".into()),
            ForwardFrame::Binary(Bytes::from_static(b"\x00\x01")),
            ForwardFrame::Close {
                code: Some(1000),
                reason: String::new(),
            },
        ]
    );
    {
        let recorded = seen.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, gateway.node_id());
        assert_eq!(recorded[0].1, request);
        assert_eq!(*runs.lock().unwrap(), 1);
    }

    gateway.shutdown().await.unwrap();
    owner.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_rejects_wrong_secret_and_handler_refusal_before_running() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let runs = Arc::new(Mutex::new(0));
    let owner = start_cluster(options(
        "good-secret",
        Vec::new(),
        Some(runtime(
            EchoForward {
                seen: seen.clone(),
                runs: runs.clone(),
                refuse: Some(ForwardRefusal::Unavailable {
                    reason: "busy".into(),
                }),
            },
            ForwardLimits::default(),
        )),
    ))
    .await
    .unwrap();
    let seed = owner.direct_seed().unwrap();

    let wrong = start_cluster(options("wrong-secret", vec![seed.clone()], None))
        .await
        .unwrap();
    let error = wrong
        .forward_to(&owner.node_id(), header("rejected-1"))
        .await
        .err()
        .expect("wrong secret must be rejected");
    assert!(
        matches!(
            error,
            ClusterError::ForwardRefused {
                refusal: ForwardRefusal::InvalidProof { .. },
                ..
            }
        ),
        "{error:?}"
    );
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(*runs.lock().unwrap(), 0);

    let gateway = start_cluster(options("good-secret", vec![seed], None))
        .await
        .unwrap();
    let error = gateway
        .forward_to(&owner.node_id(), header("rejected-2"))
        .await
        .err()
        .expect("handler refusal must be returned");
    assert!(
        matches!(
            error,
            ClusterError::ForwardRefused {
                refusal: ForwardRefusal::Unavailable { .. },
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(*runs.lock().unwrap(), 0);

    gateway.shutdown().await.unwrap();
    wrong.shutdown().await.unwrap();
    owner.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_allowlist_accepts_without_proof_and_limits_headers_and_frames() {
    let owner_secret = iroh::SecretKey::from_bytes(&[21; 32]);
    let gateway_secret = iroh::SecretKey::from_bytes(&[22; 32]);
    let owner_id = sap_cluster::NodeId::from_endpoint_id(owner_secret.public());
    let gateway_id = sap_cluster::NodeId::from_endpoint_id(gateway_secret.public());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let runs = Arc::new(Mutex::new(0));
    let discovery: Arc<dyn PeerDiscovery> = Arc::new(StaticDiscovery::default());
    let mut owner_options = ClusterOptions::new(
        "sap-forward-allowlist",
        AdmissionPolicy::new([gateway_id.clone()], None).unwrap(),
        discovery.clone(),
    );
    owner_options.node_key = Some(
        owner_secret
            .to_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    );
    owner_options.bind_addr = Some("127.0.0.1:0".parse().unwrap());
    owner_options.relay_mode = ClusterRelayMode::Disabled;
    owner_options.forward = Some(runtime(
        EchoForward {
            seen: seen.clone(),
            runs: runs.clone(),
            refuse: None,
        },
        ForwardLimits {
            max_header_bytes: 512,
            max_frame_bytes: 64,
            ..ForwardLimits::default()
        },
    ));
    let owner = start_cluster(owner_options).await.unwrap();
    let seed = owner.direct_seed().unwrap();
    let mut gateway_options = ClusterOptions::new(
        "sap-forward-allowlist",
        AdmissionPolicy::new([owner_id.clone()], None).unwrap(),
        discovery,
    );
    gateway_options.seeds = vec![seed];
    gateway_options.node_key = Some(
        gateway_secret
            .to_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    );
    gateway_options.bind_addr = Some("127.0.0.1:0".parse().unwrap());
    gateway_options.relay_mode = ClusterRelayMode::Disabled;
    let gateway = start_cluster(gateway_options).await.unwrap();

    let mut large_header = header("large-header");
    large_header.user_ref = Some("x".repeat(1024));
    let error = gateway
        .forward_to(&owner_id, large_header)
        .await
        .err()
        .expect("oversized header must be refused");
    assert!(
        matches!(error, ClusterError::ForwardRefused { .. }),
        "{error:?}"
    );

    let connection = gateway
        .forward_to(&owner_id, header("small"))
        .await
        .unwrap();
    let sender = connection.sender();
    sender
        .send(ForwardFrame::Binary(Bytes::from(vec![7_u8; 128])))
        .await
        .unwrap();
    let mut connection = connection;
    let result = tokio::time::timeout(Duration::from_secs(2), connection.recv())
        .await
        .unwrap();
    assert!(
        matches!(result, Some(Err(_)) | None),
        "oversized frame should close/error: {result:?}"
    );
    assert_eq!(*runs.lock().unwrap(), 1);

    gateway.shutdown().await.unwrap();
    owner.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_enforces_connection_limit_and_idle_timeout() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let runs = Arc::new(Mutex::new(0));
    let owner = start_cluster(options(
        "cluster-secret",
        Vec::new(),
        Some(runtime(
            EchoForward {
                seen: seen.clone(),
                runs: runs.clone(),
                refuse: None,
            },
            ForwardLimits {
                max_connections: 1,
                idle_timeout: Duration::from_millis(200),
                channel_capacity: 1,
                ..ForwardLimits::default()
            },
        )),
    ))
    .await
    .unwrap();
    let seed = owner.direct_seed().unwrap();
    let gateway = start_cluster(options("cluster-secret", vec![seed], None))
        .await
        .unwrap();

    let first = gateway
        .forward_to(&owner.node_id(), header("first"))
        .await
        .unwrap();
    let second = gateway
        .forward_to(&owner.node_id(), header("second"))
        .await
        .err()
        .expect("connection limit must refuse a second forward");
    assert!(
        matches!(second, ClusterError::ForwardUnavailable { .. }),
        "{second:?}"
    );

    // Idle first connection is closed by the owner, releasing its slot.
    let mut first = first;
    let closed = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(frame) = first.recv().await {
            if frame.is_err() {
                return true;
            }
        }
        true
    })
    .await
    .expect("idle connection was not closed");
    assert!(closed);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let third = gateway
        .forward_to(&owner.node_id(), header("third"))
        .await
        .expect("slot should be released after idle close");
    let sender = third.sender();
    sender
        .send(ForwardFrame::Text("again".into()))
        .await
        .unwrap();
    let mut third = third;
    let reply = tokio::time::timeout(Duration::from_secs(2), third.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(reply, ForwardFrame::Text("echo:again".into()));

    gateway.shutdown().await.unwrap();
    owner.shutdown().await.unwrap();
}
