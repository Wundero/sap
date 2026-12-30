# Issue 153 remote execution re-review fixes

- Live output delivery is now a selected operation against both the live idle deadline
  and `events_tx.closed()` instead of awaiting `send_output` inside another select branch.
  A slow/non-reading consumer can no longer pin the handler and capacity lease/permit
  past `live_timeout`; a blocked pending send times out, drops the handler future, and
  releases capacity. `Activity` is touched on successful event delivery rather than when
  the handler enqueues into the output channel, so slow-but-progressing drains reset the
  idle timer while a stalled consumer times out.
- Cancellation/client-disconnect is now a distinct `RemoteFailure::Cancelled` (mapped
  from `ClusterError::RemoteCancelled`) and is never cached as a permanent dedup
  `Failed(Execution)`. The dedup reservation is abandoned on cancellation, so retrying
  the same request id can execute again.
- Wire input pump EOF without the input-end frame sends a cancellation error into the
  handler input channel before cancelling the connection, preventing truncated streams
  from looking like clean EOF and auditing success. Read errors also feed a cancellation
  error and cancel the serving future.
- Cached replays acquire an in-flight permit and send each chunk/final event through a
  bounded `finalize_timeout` + `events_tx.closed()` select, matching Run delivery bounds.
- Duplicate request waiters inside `serve_connection` race `service.accept` against
  `connection.closed()`, so a disconnected waiter releases its connection permit
  immediately instead of waiting for the dedup deadline.
- Added tests for slow live consumer timeout/capacity release, live delivery resetting
  idle time during slow drain, cancellation retry, cached replay permit/finalize bounds,
  truncated input-end audit failure over iroh, and duplicate waiter disconnect
  cancellation over iroh.

Not covered here: real #146 backend execution/audit persistence wiring, distributed
dedup across nodes, gateway session forwarding, DNS auto-join, and cloud/manual validation.
