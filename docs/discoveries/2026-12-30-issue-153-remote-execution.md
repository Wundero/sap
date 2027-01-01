# Issue 153 remote execution, step 3

- Remote step execution lives in `sap-cluster` behind a dedicated iroh ALPN
  (`/sap/remote/1`) and bidirectional QUIC streams, never in gossip. Requests carry only
  an idempotency id, `WorkKind`, `StepKind` (live transcription, batch clips,
  diarization, word timing), required models, and compliance requirements; input/output
  bytes are framed separately after an accepted handshake.
- `RemoteService` checks allowlist/shared-secret admission proof (HMAC bound to sender id
  and request header), then compliance for the executing node, then reserves a request id
  in the dedup table, an in-flight permit, and a `CapacityTracker` lease. Duplicate ids
  wait on a watch channel for the single in-progress execution and replay cached
  success/failure; refusals before acceptance remove the reservation so retry is safe.
- Limits are enforced at several layers: header/chunk/input/output byte caps, bounded
  mpsc channels in both service and wire paths (slow consumers backpressure handlers),
  global in-flight limit, request/live execution timeouts, and dedup cache TTL/size.
  The iroh wire handler explicitly drops the input channel sender on input end and waits
  for `send.stopped()` before returning, otherwise QUIC dropped the connection before the
  final completion/refusal frame was read by the client.
- Nodes remember direct addresses of gossip neighbors via `Endpoint::remote_info` on
  `NeighborUp` and add them to the memory lookup, so a node that only seeded another can
  dial it for remote requests even with relay disabled. DNS/automatic join remains step 4.
- `RemoteClient` prefers local execution only when the local advertisement is not draining
  and holds the required models; local service refusal (`NodeFull`/compliance) falls back
  to `route_work` candidates with the local node filtered out. Retryable refusals and
  pre-input timeouts use the same request id; buffered requests can retry timeouts, while
  streaming input is only preserved/replayed until a receiver accepts it.
- Audit records are emitted by the executing node's `RemoteAuditSink` and returned in
  completion metadata, both naming requester and executor. Server wiring is deferred:
  `ClusterOptions.remote`/`RemoteRuntime` are the integration points for #146
  `StepHandler` backends, #147 scheduling/free-slot sync with the shared `CapacityTracker`,
  and persisting `RemoteAuditRecord` into the existing model audit table with executor
  node parameters. No server scheduling dependency was added to `sap-cluster`.

Not covered here: real #146 model backends over remote execution, server audit table
persistence, cross-node dedup for a timed-out accepted buffered request, gateway session
forwarding, DNS auto-join, and Fargate/EC2 validation.
