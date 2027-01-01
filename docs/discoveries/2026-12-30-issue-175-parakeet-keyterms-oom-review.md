# Discoveries — issue #175 OOM classification review fix

- **OOM classification before redaction**: `engine_error` previously built the
  sanitized message first and `is_out_of_memory_error` classified the redacted text,
  so a policy keyterm such as `memory` could rewrite `CUDA out of memory` into
  `CUDA out of [redacted]` and disable batch halving/serial fallback. Error formatting
  now classifies the raw native message first and appends a stable punctuation-only
  marker (`sap_processing::OOM_ERROR_MARKER`, ` [!]`) after redaction. The marker is
  recognized explicitly by `is_out_of_memory_error`, so `EngineError`,
  `engine_error_text`, `ClipResult::Error`, and `TranscribeError`/batching all retain
  OOM classification without reintroducing policy text into the message.
- **Case-insensitive, one-character-safe redaction**: engine error redaction now
  applies Unicode lowercase folding case-insensitively (matching keyterm matching),
  trims secrets, and redacts single-character terms too. Because a one-character term
  could otherwise be reintroduced by the `[redacted]` placeholder itself, the
  placeholder falls back to an empty string when it contains any policy secret; the
  punctuation-only OOM marker is appended after redaction and also avoids letters.
- **Tests**: `sap-gpu-worker` unit tests cover keyterm `memory` with raw
  `CUDA out of memory` / uppercase variant (no leak, OOM classifier true, marker
  present), a one-character keyterm, and case-normalized policy text leaking. The
  batching classifier test covers the marker itself.
