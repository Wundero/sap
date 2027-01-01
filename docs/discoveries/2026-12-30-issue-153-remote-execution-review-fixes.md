# Issue 153 remote execution review fixes

- Dedup entries are keyed by authenticated `(requester, request_id)` and store a canonical
  header fingerprint (sorted required models, serialized header, SHA-256). Different
  requesters with the same id execute independently, and the same requester reusing an id
  with a different header gets `RequestConflict` instead of another request's output or
  audit. Cached accepts keep the real requester instead of replacing it with the receiver.
- Live streams no longer accumulate or cache output: server `RemoteOutput` leaves total
  output uncapped for live requests (per-chunk limits and bounded channels still apply),
  the service does not retain live chunks for dedup replay, and client
  `RemoteExecution::recv` does not retain consumed chunks (only `collect` buffers up to
  the client limit). Live execution uses a reset-on-activity idle timeout rather than a
  total timeout; activity is touched by input chunks and successful output sends. Live
  completed dedup entries retain only completion/audit metadata.
- The dedup cache now tracks total cached bytes with `RemoteLimits::max_cached_bytes`
  (evicting oldest completed entries and declining to cache oversized outputs), and
  entries remain bounded by count/TTL.
- Client routing retries transport/open errors and open timeouts across candidates and
  enforces one overall deadline across retries by splitting remaining time between
  remaining candidates. It retries only pre-input failures: post-acceptance execution
  failures, timeouts, and cached `RemoteOpen::Failed` responses return immediately so
  work/audit are not duplicated. Local execution likewise only falls back on retryable
  pre-input refusals.
- Capacity lease and in-flight permit are dropped immediately after execution completes,
  before bounded audit (`audit_timeout`) and final event delivery (`finalize_timeout`).
  Dropping a `RemoteExecution`/event stream cancels the handler: the service selects on
  `events_tx.closed()`, the iroh client output task selects on `event_tx.closed()`,
  aborts the input task, and closes the connection; the server turns stream EOF/reset
  before `InputEnd` into cancellation and closes the connection.
- Protocol resource safety: request header reads are bounded by `handshake_timeout`,
  concurrent protocol connections by `max_connections`, accepted requests by execution
  timeout/idle timeout, and input/output/control frames share
  `REMOTE_MAX_FRAME_BYTES`. Header/chunk/full-frame limit violations return structured
  `PayloadTooLarge` failures instead of closing silently; control response frames use the
  full frame limit rather than the request header cap (otherwise a small configured header
  cap truncated `Completed`/`Failed` responses).
- Client input write failures are stored separately and only surfaced if the server did
  not deliver a valid completion/failure, so they cannot race ahead of a valid final
  frame. Request validation rejects empty `required_models` and mismatched
  `StepKind`/`WorkKind` live/recording combinations.

Not covered here: real #146 backend execution/audit persistence wiring, distributed
dedup across nodes, gateway session forwarding, DNS auto-join, and cloud/manual validation.
