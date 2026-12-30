# Issue 153 join and gateway forwarding, step 4

- Stable-name discovery now lives in `sap-cluster` behind a `DiscoveryResolver` trait
  (`txt`, `srv`, `addrs`) with a hickory adapter in the server, so joining can be verified
  with a fake resolver and local iroh. TXT entries resolve DNS hostnames (`node_id@host:port`)
  to A/AAAA addresses; SRV gateway targets get node ids from a `<node_id>.host` label or a
  TXT record at the target host. Every discovery tick recomputes peers from the resolver
  without caching, so removed records vanish naturally. Malformed or unresolvable entries
  are logged and skipped.
- Stale-entry cleanup: leaving and expired peers lose their memory-lookup addresses,
  dynamic-join markers, and (after expiry) `seen_incarnations` history, and stale
  discovered-but-unhealthy peers are dropped from remembered discovery state. This avoids
  old endpoint/incarnation entries blocking or misrouting restarts.
- Gateway forwarding uses a dedicated `/sap/forward/1` iroh ALPN and bounded framed
  WebSocket message relay (`ForwardFrame` text/binary/close/ping/pong). Admission mirrors
  remote execution: allowlist or `sap-forward-v1` HMAC bound to the authenticated requester
  and canonical header. The owner handler rechecks local session ownership and validates
  backends against its own pipeline, while the gateway keeps caller auth, resource
  authorization, profile checks, and quota reservation. `ForwardLimits` bounds header,
  frame, channel capacity, connections, handshake, and activity-reset idle time. `forward_to`
  maps owner refusals to structured `ForwardRefusal`; server attach paths forward before
  upgrade so failures remain 503 instead of a broken socket.
- Server stream handlers now use a small `LiveSocket` abstraction implemented for axum
  `WebSocket` and a channel-backed forwarded socket. `ForwardState` is installed into the
  cluster forward handler after `AppState` exists (avoiding the cluster/AppState startup
  cycle). Single-node and local-owner paths keep the original WebSocket behavior.
- Metrics: `ClusterHandle::metrics()`/`GET /v1/cluster/metrics` (scope `metrics:read`)
  report per-model planned `copies`, `loaded_copies`, summed `free_slots` per work kind,
  `refused_work` counters from session/remote `NodeFull` refusals, and `moves` from
  placement changes after first placement. Load changes do not increment moves. Test DB
  used a fresh database because the shared `sap_test` database had a migration checksum
  mismatch unrelated to this branch.
- Deferred/not covered: real public DNS records and DNS server validation, cloud
  Fargate/EC2 verification, real #146 model backends/audit persistence over remote
  execution, #147 scheduling/free-slot synchronization, and real live transcription through
  forwarded connections with loaded models (the server integration test intentionally uses
  an unready owner pipeline to exercise relay and snapshot/chunk behavior without weights).
