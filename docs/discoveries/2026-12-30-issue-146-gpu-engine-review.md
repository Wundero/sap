# Discoveries — issue #146 GPU engine review fixes

- **Degraded decodes succeed instead of failing jobs**: `transcribe-cpp` reports
  `OutputTruncated` and `OutputRepetition` with an optional partial transcript. The
  engine now maps these through a shared pure `map_transcribe_result` function,
  preserving the partial transcript (or an empty transcript when absent) and adding
  `output_truncated` / `output_repetition` to `Transcript.warnings` rather than turning
  them into per-clip errors. `InputTooShort` maps to an empty transcript; aborted and
  genuine failures remain errors. The same pure mapping is ready for the batch path.
- **Word confidence from token probabilities**: Parakeet token `p` values are averaged
  per word using `Word.first_token`/`n_tokens`, ignoring NaN; missing/out-of-range or
  all-NaN ranges stay `None`, so models without token confidence never report 0/1.
- **Cooperative cancellation**: added `ChildRequest::Cancel { request_id }`. The child
  protocol reads stdin on a scoped thread so `Cancel` can flip the active request's
  `CancelHandle` (aliased to `transcribe_cpp::CancelToken` with the engine feature)
  while the engine blocks in `Session::run`. Each request gets a fresh token installed
  with `Session::set_cancel_token` and cleared after the run; `Error::Aborted` maps to an
  aborted clip error. The supervisor sends `Cancel` on timeout, waits a bounded grace
  period, then follows the existing crash/kill/restart path. Tests cover child-loop
  cancellation/reuse, timeout cancel-before-kill/retry, protocol round-trip, and each
  pure mapping variant with and without partials.
