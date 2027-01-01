# Discoveries — issue #146 supervisor review fixes

- **Stable IDs**: mapped `transcribe_cpp` transcripts now assign fresh v4 UUIDs to every
  utterance and word; nil IDs collided with rolling-correction primary-key and word-span
  assumptions. Mapping tests assert non-nil, unique IDs.
- **Bounded protocol frames**: both blocking and async JSON-lines readers now fill from
  the reader's fixed buffer and consume at most `MAX_FRAME_BYTES` before extending the
  line vector, instead of detecting oversize only after `read_until` buffered unbounded
  bytes. Small-limit unit tests cover both paths.
- **Explicit unload**: child protocol, engine, test child, and supervisor now support
  unloading one model. Shared children keep remaining models loaded; unloading the last
  model (or a per-model child) stops and reaps the child. Health records the model as not
  loaded, and later transcription returns `ModelNotLoaded`.
- **Load/protocol recovery**: a child `Loaded` response that omits a requested
  model/version is treated as a protocol failure: the previous model set is restored, the
  child is stopped, and health reports the failure. Child exits before `Ready` or during
  `Load` are covered by tests and leave no child PID behind.
- **Metrics and per-clip errors**: crash accounting no longer increments request failures
  a second time; each transcribe attempt increments `requests_total` once and failed
  attempts/error results increment `failures_total` once. Normal per-clip errors keep the
  model loaded, record `last_error`, and clear it on the next clean response.
- **Keyterms/languages**: `GpuTranscriber` expands all keyterm variants via
  `expand_keyterms` and propagates manifest `capabilities.languages` through
  `Transcriber::supported_languages()`.
