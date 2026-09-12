# Live API Reference

> **Status**: fully implemented. Every endpoint, the WebSocket event protocol,
> the chunk framing (including the channel flag), and the token format below
> match the running code. Nothing here is planned or stubbed.

## Endpoints

| Method | Path | Auth | Description |
|---|---|---|---|
| `POST` | `/v1/live-sessions` | none | Create a live session; returns tokens. |
| `GET` | `/v1/live-sessions/{session_id}` | none | Session metadata (state, recording size). |
| `GET` | `/v1/live-sessions/{session_id}/stream` | query `access_token` | WebSocket upgrade. |
| `POST` | `/v1/live-sessions/{session_id}/submit-for-processing` | Bearer | Hand off the recording to the async pipeline. |
| `POST` | `/v1/auth/refresh` | none | Mint a new access token from a refresh token. |
| `GET` | `/health` (live-gateway) | none | Liveness plus subsystem status (VAD, LID, router). |
| `POST` | `/v1/fallback-ingest/{session_id}/chunks` | Bearer | HTTP fallback chunk ingestion. |
| `GET` | `/health` (fallback-ingest) | none | Liveness. |
| `GET` | `/stream` (asr-live-fast-en / asr-live-fallback) | none | Direct WebSocket to a model service. |
| `GET` | `/health` (asr-live-fast-en / asr-live-fallback) | none | Liveness. |

There is no list-sessions endpoint and no explicit close endpoint. Sessions
close when their last WebSocket stream disconnects.

---

## `POST /v1/live-sessions`

```json
// request (all fields optional)
{
  "rolling_correction": {
    "enabled": true,
    "mode": "window_lifetime",
    "window_lifetime_seconds": 30
  },
  "progressive_offline_quality": false
}
```

`rolling_correction.mode` is `"window_lifetime"` or `"turn_count"`. When
`enabled` is true, `mode` is required; `window_lifetime` requires
`window_lifetime_seconds` in `[15, 900]` and forbids `turn_count`; `turn_count`
requires `turn_count` in `[5, 50]` and forbids `window_lifetime_seconds`.
`progressive_offline_quality` is mutually exclusive with
`rolling_correction.enabled == true`.

```json
// 201 Created
{
  "session_id": "<uuid>",
  "access_token": "sap_at_v1.…",
  "access_token_expires_at": "<RFC3339>",
  "refresh_token": "sap_rt_v1.…",
  "refresh_token_expires_at": "<RFC3339>"
}
```

## `GET /v1/live-sessions/{session_id}`

```json
// 200 OK
{
  "session_id": "<uuid>",
  "state": "open",
  "created_at": "<RFC3339>",
  "recording_size_bytes": 12345
}
```

`state` is one of `open`, `closed`, `awaiting_close_and_process`, `submitted`,
`expired`. `recording_size_bytes` is omitted when no recording exists. A
nonexistent session returns `404 { "error": "session_not_found" }`.

## `GET /v1/live-sessions/{session_id}/stream` (WebSocket)

Auth via query token: `?access_token=<token>`. The token's `session_id` must
match the URL path and the session must be in state `open`. Rejections happen
before upgrade:

- `401 { "error": "unauthorized", "reason": "missing_token" }`
- `401 { "error": "unauthorized", "reason": "invalid_token" }`
- `401 { "error": "unauthorized", "reason": "session_id_mismatch" }`
- `404 { "error": "session_not_found" }`

On accept, the server immediately sends a `stream_ack` carrying the
server-assigned `stream_id` for this connection. Each WebSocket connection is
one stream; a session may hold multiple.

### Chunk framing (client to server, binary)

```
[sequence_index: u32 BE][payload_length: u32 BE][flags: u8][channel_index: u8?][payload]
```

| Byte range | Field |
|---|---|
| 0..4 | `sequence_index` (u32, big-endian) |
| 4..8 | `payload_length` (u32, big-endian) |
| 8 | `flags` (u8) |
| 9 (only if `flags & 0x04`) | `channel_index` (u8) |

Flags: `0x01` audio chunk, `0x02` end-of-stream, `0x04` channel present. The
header is 9 bytes without the channel flag, 10 bytes with it. `payload_length`
counts payload bytes only. Payload is 16 kHz mono 16-bit little-endian PCM.

Sequence indices are monotonic per `(stream_id, channel_index)`. The server
deduplicates and reorders per track, and acks only on contiguous advancement.

---

## WebSocket event protocol

All server-to-client messages are JSON text frames with a discriminating
`type` field (`#[serde(tag = "type", rename_all = "snake_case")]`). The
authoritative schema is `sap-live-core/src/events.rs`.

Timeline-scoped events carry `stream_id` + `channel`. `stream_ack` is
connection-scoped and carries `stream_id` + `watermark`. Every added field is
`#[serde(default)]`, so V1-shaped JSON (single stream, channel 0) still
deserializes.

### Server to client events

```json
{ "type": "turn_start", "stream_id": "0", "channel": 0,
  "language": "en", "confidence": 0.9, "ts": 1.5 }
```

```json
{ "type": "partial_text", "stream_id": "0", "channel": 0,
  "text": "…", "ts": 1.5,
  "word_refs": [ { "word": "hello", "start": 0.0, "end": 0.3, "confidence": 0.98 } ] }
```

```json
{ "type": "final_text", "stream_id": "0", "channel": 0,
  "text": "…", "ts": 1.5, "word_refs": null }
```

```json
{ "type": "turn_end", "stream_id": "0", "channel": 0, "ts": 4.2 }
```

```json
{ "type": "correction", "stream_id": "0", "channel": 0,
  "window": { "start_ts": 1.0, "end_ts": 3.0 },
  "spans": [ { "start_char": 0, "end_char": 5, "old_text": "helo", "new_text": "hello" } ] }
```

```json
{ "type": "ack", "stream_id": "0", "channel": 0, "watermark": 42 }
```

```json
{ "type": "stream_ack", "stream_id": "4", "watermark": 0 }
```

Field reference:

| Event | Fields |
|---|---|
| `turn_start` | `stream_id` (string), `channel` (u8), `language` (string|null), `confidence` (float|null), `ts` (float) |
| `partial_text` | `stream_id`, `channel`, `text`, `ts`, `word_refs` (array|null) |
| `final_text` | `stream_id`, `channel`, `text`, `ts`, `word_refs` (array|null) |
| `turn_end` | `stream_id`, `channel`, `ts` |
| `correction` | `stream_id`, `channel`, `window` (`{start_ts,end_ts}`|null), `spans` (array) |
| `ack` | `stream_id`, `channel`, `watermark` (u32) |
| `stream_ack` | `stream_id`, `watermark` (u32) |

`word_refs` is `null` or an array of `{ word, start, end, confidence }`. Both
ASR tiers currently emit `word_refs: null`. `ack.watermark` and
`stream_ack.watermark` are the highest contiguous sequence index plus one.
`correction.window` is the re-decoded audio range; `correction.spans` carry
character offsets into the fast-tier transcript of that window. A span with
`old_text` empty is an insert, `new_text` empty is a delete, both non-empty a
replace.

`auth_refresh` exists as a `LiveEvent` variant but is **never emitted** by the
server. In-band refresh is handled by the control messages below.

### Non-`LiveEvent` control messages (server to client)

```json
{ "type": "token_expiring", "expires_in_seconds": 300 }
```

```json
{ "type": "auth_refresh_error", "reason": "rate_limited" }
```

`token_expiring` is sent once, 300 seconds before the access token expires.
`auth_refresh_error` reasons: `rate_limited`, `invalid_token_format`,
`invalid_signature`, `token_expired`, `session_id_mismatch`, `invalid_token`.

### Client to server

Binary frames (chunks, see above) plus one text message:

```json
{ "type": "auth_refresh", "access_token": "<new>" }
```

In-band refresh is rate-limited to once per 30 seconds per connection. A
rejected refresh never disconnects the client; the previous token stays active
and its natural expiry governs the session lifetime.

---

## `POST /v1/live-sessions/{session_id}/submit-for-processing`

Authenticated with `Authorization: Bearer <access_token>`; the token's session
must match the path. The body mirrors the async `TranscriptionRequest` minus
`audio_path` (the recording supplies the audio). All fields optional:

```json
{
  "num_speakers": 3,
  "keyterms": ["meeting", "decision"],
  "language": "en",
  "webhook_url": "https://example.com/hook",
  "escalation_width": 1,
  "escalation_threshold": 0.8,
  "snr_threshold": 10.0,
  "qa_flag_threshold": 0.9,
  "speaker_source": { "type": "in_cluster", "ids": ["spk-1"] }
}
```

`num_speakers` here is a plain `u32` (mapped to `{min: n, max: n}`), and
`keyterms` is an array of plain strings. V2-only knobs (prompt, find/replace,
mode, filler filter, `speaker_labels`, `replace_labels_in_transcript`,
`channel_speakers`) are not accepted on this route.

State-dependent responses:

| Session state | HTTP | Body |
|---|---|---|
| `closed` | 202 | `{ "job_id": "…", "status": "queued_immediate" }` |
| `open` | 202 | `{ "job_id": "…", "status": "queued_at_close" }` |
| `awaiting_close_and_process` | 200 | `{ "job_id": "…", "status": "queued_at_close" }` |
| `submitted` | 200 | `{ "job_id": "…", "status": "submitted" }` |
| `expired` | 410 | `{ "error": "session_expired" }` |
| not found | 404 | `{ "error": "session_not_found" }` |
| closed, no recording | 422 | `{ "error": "recording_missing" }` |

Submitting while `open` pre-allocates the job and auto-fires on close.
Submitting while `closed` enqueues immediately. The result is retrieved via the
async pipeline's `GET /v1/transcriptions/{job_id}` (see
[docs/api.md](api.md)).

## `POST /v1/auth/refresh`

```json
// request
{ "refresh_token": "sap_rt_v1.…" }

// 200 OK
{ "access_token": "sap_at_v1.…", "access_token_expires_at": "<RFC3339>" }
```

Returns **only** a new access token; refresh tokens are non-rotating. Errors:
`401 { "error": "invalid_refresh_token", "reason": "invalid_refresh_token" }`.

## Token format

- **Access token**: `sap_at_v1.<base64url payload>.<base64url HMAC>`. The
  payload is base64url JSON `{ "session_id": "<uuid>", "exp": <unix>, "iat":
  <unix> }`. The HMAC-SHA256 is computed over `sap_at_v1.<payload>` (everything
  before the final `.`) and base64url-encoded. Default TTL 2h.
- **Refresh token**: `sap_rt_v1.<64 hex chars>`, an opaque 32-byte random value
  stored in Redis under `refresh_token:{hex}` with TTL (default 24h).

The signing key is `SAP_AUTH_SECRET` (or `SAP_AUTH_SECRET_FILE`), minimum 32
bytes, fail-closed at startup. Token lifetimes are configurable via
`SAP_AUTH_ACCESS_TOKEN_TTL` and `SAP_AUTH_REFRESH_TOKEN_TTL`.

## `POST /v1/fallback-ingest/{session_id}/chunks`

Raw framed binary body, `Authorization: Bearer`. Cross-checks the token's
session against the path, parses one frame, reorders, and appends. Returns the
watermark (next expected sequence index):

```json
{ "ack": true, "watermark": 1 }
```

Errors: `401 { "error": "unauthorized", "reason": "<category>" }` for bad
tokens, `400 { "error": "invalid_frame" }` for malformed frames, `500
{ "error": "write_failed" }` on write failure.

## Model services

`asr-live-fast-en` and `asr-live-fallback` expose `GET /stream` (WebSocket) and
`GET /health`. Their `/stream` accepts the same binary chunk framing and emits
`partial_text`/`final_text` (fast-en also emits `ack`). These are consumed by
the gateway's turn pipeline, not usually by clients directly.

## Related specifications

- [prds/live-transcription-v2.md](../prds/live-transcription-v2.md): live transcription V2 PRD.
- [plans/19-live-multi-stream.md](../plans/19-live-multi-stream.md): live multi-stream implementation plan.
