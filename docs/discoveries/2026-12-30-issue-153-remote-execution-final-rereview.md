# Issue 153 remote execution final re-review fixes

- Truncated/EOF cancellation is now delivered out-of-band through a shared termination
  signal checked by `ChannelInputStream`, rather than a timed/try send into the bounded
  input channel. Queued chunks drain normally, then the stream yields exactly one
  `Err(RemoteCancelled)` even when the channel was full when EOF arrived, and `None`
  afterward. Slow-drain tests cover a filled channel followed by EOF without the input-end
  frame.
- Protocol/payload errors from the input pump are preserved as
  `InputTermination::{Limit, Malformed}` and converted back to
  `ClusterError::RemoteLimit` / `MalformedMessage`, so oversized input frames produce
  structured `PayloadTooLarge` failures and audit errors instead of being mislabeled as
  cancellation. Only stream/connection read failures and truncated EOF without the
  input-end frame map to cancellation.
- On cancellation, the dedup reservation is abandoned before awaiting the audit sink, so
  duplicate waiters/retries are not blocked by `audit_timeout`.
- Cached replay delivery uses one overall `finalize_timeout` deadline (`timeout_at`)
  across all cached chunks and the completion event instead of a fresh timeout per chunk.
- Added tests for out-of-band termination after queued chunks, slow-handler drain of a
  filled channel before truncation error, preserved oversized-frame payload-limit error,
  cancellation abandoning dedup behind a blocked audit, and cached replay overall
  deadline.

Not covered here: real #146 backend execution/audit persistence wiring, distributed
dedup across nodes, gateway session forwarding, DNS auto-join, and cloud/manual validation.
