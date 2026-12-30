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

struct HangingAccept;

#[async_trait]
impl ForwardHandler for HangingAccept {
    async fn accept(
        &self,
        _requester: &sap_cluster::NodeId,
        _header: &ForwardRequestHeader,
    ) -> Result<(), ForwardRefusal> {
        std::future::pending::<()>().await;
        Ok(())
    }

    async fn run(
        &self,
        _requester: sap_cluster::NodeId,
        _header: ForwardRequestHeader,
        _io: ForwardIo,
    ) -> Result<(), ClusterError> {
        Ok(())
    }
}

fn options_with_admission(
    admission: AdmissionPolicy,
    seeds: Vec<String>,
    forward: Option<ForwardRuntime>,
) -> ClusterOptions {
    let discovery: Arc<dyn PeerDiscovery> = Arc::new(StaticDiscovery::default());
    let mut options = ClusterOptions::new("sap-forward-iroh-test", admission, discovery);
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

fn options(secret: &str, seeds: Vec<String>, forward: Option<ForwardRuntime>) -> ClusterOptions {
    options_with_admission(
        AdmissionPolicy::new(Vec::new(), Some(secret.into())).unwrap(),
        seeds,
        forward,
    )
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
        expires_at_ms: Some(123_456_789),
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
        matches!(
            second,
            ClusterError::ForwardRefused {
                refusal: ForwardRefusal::Overloaded,
                ..
            }
        ),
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

    // Explicit close releases the owner connection slot for a later forward.
    sender
        .send(ForwardFrame::Close {
            code: Some(1000),
            reason: String::new(),
        })
        .await
        .unwrap();
    let mut third = third;
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(frame) = third.recv().await {
            if frame.is_err() || matches!(frame, Ok(ForwardFrame::Close { .. })) {
                break;
            }
        }
    })
    .await;
    drop(third);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let fourth = loop {
        match gateway.forward_to(&owner.node_id(), header("fourth")).await {
            Ok(connection) => break connection,
            Err(ClusterError::ForwardRefused {
                refusal: ForwardRefusal::Overloaded,
                ..
            }) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("slot was not reused after close: {error:?}"),
        }
    };
    let sender = fourth.sender();
    sender
        .send(ForwardFrame::Text("reused".into()))
        .await
        .unwrap();
    let mut fourth = fourth;
    let reply = tokio::time::timeout(Duration::from_secs(2), fourth.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(reply, ForwardFrame::Text("echo:reused".into()));

    gateway.shutdown().await.unwrap();
    owner.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_rejects_missing_proof_and_non_allowlisted_requesters() {
    let dummy =
        sap_cluster::NodeId::from_endpoint_id(iroh::SecretKey::from_bytes(&[99; 32]).public());

    // Shared-secret owner with an allowlist that does not contain the dialer: the
    // dialer uses an allowlist-only admission policy so it sends no proof.
    let secret_owner = start_cluster(options_with_admission(
        AdmissionPolicy::new([dummy.clone()], Some("required-secret".into())).unwrap(),
        Vec::new(),
        Some(runtime(
            EchoForward {
                seen: Arc::new(Mutex::new(Vec::new())),
                runs: Arc::new(Mutex::new(0)),
                refuse: None,
            },
            ForwardLimits::default(),
        )),
    ))
    .await
    .unwrap();
    let seed = secret_owner.direct_seed().unwrap();
    let no_secret_gateway = start_cluster(options_with_admission(
        AdmissionPolicy::new([dummy.clone()], None).unwrap(),
        vec![seed.clone()],
        None,
    ))
    .await
    .unwrap();
    let error = no_secret_gateway
        .forward_to(&secret_owner.node_id(), header("missing-proof"))
        .await
        .err()
        .expect("missing proof must be refused");
    assert!(
        matches!(
            error,
            ClusterError::ForwardRefused {
                refusal: ForwardRefusal::Unauthorized { .. },
                ..
            }
        ),
        "{error:?}"
    );

    // Allowlist-only owner without the dialer rejects it as non-allowlisted.
    let allowlist_owner = start_cluster(options_with_admission(
        AdmissionPolicy::new([dummy.clone()], None).unwrap(),
        Vec::new(),
        Some(runtime(
            EchoForward {
                seen: Arc::new(Mutex::new(Vec::new())),
                runs: Arc::new(Mutex::new(0)),
                refuse: None,
            },
            ForwardLimits::default(),
        )),
    ))
    .await
    .unwrap();
    let allowlist_seed = allowlist_owner.direct_seed().unwrap();
    let outsider = start_cluster(options_with_admission(
        AdmissionPolicy::new([dummy], None).unwrap(),
        vec![allowlist_seed],
        None,
    ))
    .await
    .unwrap();
    let error = outsider
        .forward_to(&allowlist_owner.node_id(), header("non-allowlisted"))
        .await
        .err()
        .expect("non-allowlisted requester must be refused");
    assert!(
        matches!(
            error,
            ClusterError::ForwardRefused {
                refusal: ForwardRefusal::Unauthorized { .. },
                ..
            }
        ),
        "{error:?}"
    );

    no_secret_gateway.shutdown().await.unwrap();
    secret_owner.shutdown().await.unwrap();
    outsider.shutdown().await.unwrap();
    allowlist_owner.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_handshake_timeout_covers_hanging_handler_acceptance() {
    let owner = start_cluster(options(
        "cluster-secret",
        Vec::new(),
        Some(runtime(
            HangingAccept,
            ForwardLimits {
                handshake_timeout: Duration::from_millis(150),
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
    let started = tokio::time::Instant::now();
    let error = tokio::time::timeout(
        Duration::from_secs(3),
        gateway.forward_to(&owner.node_id(), header("hanging-accept")),
    )
    .await
    .expect("owner did not enforce handshake timeout")
    .err()
    .expect("hanging acceptance must fail");
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(
        matches!(error, ClusterError::ForwardUnavailable { .. }),
        "{error:?}"
    );
    gateway.shutdown().await.unwrap();
    owner.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forward_front_door_bounds_many_excess_connections() {
    let owner = start_cluster(options(
        "cluster-secret",
        Vec::new(),
        Some(runtime(
            EchoForward {
                seen: Arc::new(Mutex::new(Vec::new())),
                runs: Arc::new(Mutex::new(0)),
                refuse: None,
            },
            ForwardLimits {
                max_connections: 1,
                max_header_bytes: 512,
                handshake_timeout: Duration::from_secs(1),
                idle_timeout: Duration::from_secs(5),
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
        .forward_to(&owner.node_id(), header("active"))
        .await
        .unwrap();

    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..64 {
        let gateway = gateway.clone();
        let owner_id = owner.node_id();
        tasks.spawn(async move {
            gateway
                .forward_to(&owner_id, header(&format!("excess-{index}")))
                .await
        });
    }
    let mut overloaded = 0_u32;
    let mut unavailable = 0_u32;
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(result) = tasks.join_next().await {
            match result.unwrap() {
                Ok(_) => panic!("excess forward unexpectedly accepted beyond max_connections"),
                Err(ClusterError::ForwardRefused {
                    refusal: ForwardRefusal::Overloaded,
                    ..
                }) => overloaded += 1,
                Err(ClusterError::ForwardUnavailable { .. }) => unavailable += 1,
                Err(other) => panic!("unexpected excess forward error: {other:?}"),
            }
        }
    })
    .await
    .expect("excess connections hung");
    assert_eq!(overloaded + unavailable, 64);
    assert!(
        unavailable > 0,
        "front door did not close excess connections"
    );
    assert!(
        overloaded > 0,
        "at least one bounded overflow connection should receive structured Overloaded"
    );

    let sender = first.sender();
    sender
        .send(ForwardFrame::Text("still-active".into()))
        .await
        .unwrap();
    let mut first = first;
    let reply = tokio::time::timeout(Duration::from_secs(2), first.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(reply, ForwardFrame::Text("echo:still-active".into()));
    drop(first);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        match gateway
            .forward_to(&owner.node_id(), header("after-excess"))
            .await
        {
            Ok(_connection) => break,
            Err(ClusterError::ForwardRefused {
                refusal: ForwardRefusal::Overloaded,
                ..
            }) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("normal connection unavailable after excess burst: {error:?}"),
        }
    }
    gateway.shutdown().await.unwrap();
    owner.shutdown().await.unwrap();
}
