# Live API Reference

> **Status**: the WebSocket event protocol and token format below are implemented and
> stable. The session-management HTTP endpoints are **specified but not yet implemented**
> (marked ✏️); the streaming ASR services expose `/health` + `/stream` directly today.

## Endpoints

| Method | Path | Status | Description |
|---|---|---|---|
| `POST` | `/v1/live-sessions` | ✅ | Create a live session, return tokens |
| `GET` | `/v1/live-sessions/{session_id}` | ✅ | Session metadata (state, recording size) |
| `GET` | `/v1/live-sessions/{session_id}/stream` | ✅ | WebSocket upgrade (auth via query) |
| `GET` | `/health` (live-gateway) | ✅ | Liveness + subsystem status (VAD, LID, router) |
| `POST` | `/v1/live-sessions/{session_id}/submit-for-processing` | ✏️ planned | Hand off to batch pipeline |
| `POST` | `/v1/auth/refresh` | ✏️ planned | Rotate tokens |
| `POST` | `/v1/fallback-ingest/{session_id}/chunks` | ✏️ planned | HTTP fallback ingest |
| `GET` | `/stream` (asr-live-fast-en / asr-live-fallback) | ✅ | Direct WebSocket to a model service |
| `GET` | `/health` (asr-live-fast-en / asr-live-fallback) | ✅ | Liveness |

## WebSocket event protocol

All server→client messages are JSON text frames with a discriminating `type` field
(`rename_all = "snake_case"`). This is the authoritative schema (`sap-live-core/src/events.rs`).

### Server → client events

```json
{ "type": "turn_start", "language": "en", "confidence": 0.92, "ts": 1.5 }
```
```json
{ "type": "turn_start", "language": null, "confidence": null, "ts": 1.5 }
```
```json
{ "type": "partial_text", "text": "…", "ts": 1.5,
  "word_refs": [ { "word": "hello", "start": 0.0, "end": 0.3, "confidence": 0.98 } ] }
```
```json
{ "type": "final_text", "text": "…", "ts": 1.5, "word_refs": null }
```
```json
{ "type": "turn_end", "ts": 4.2 }
```
```json
{ "type": "correction",
  "spans": [ { "start_char": 0, "end_char": 5, "old_text": "helo", "new_text": "hello" } ] }
```
```json
{ "type": "ack", "watermark": 42 }
```
```json
{ "type": "auth_refresh", "access_token": "…" }
```

`turn_start.language` is `null` and `confidence` is `null` when language identification is
unavailable (LID model missing or low confidence) — the turn routes to the fallback model.
`turn_start`/`turn_end` carry a `ts` timestamp (seconds) for turn-boundary bookkeeping (rolling
correction, progressive delivery). `word_refs` is `null` or an array of
`{word, start, end, confidence}`. `ack.watermark` is the highest `sequence_index` acknowledged.

**Currently emitted** by the live gateway: `turn_start`, `partial_text`, `final_text`,
`turn_end`, `ack`. `correction` and `auth_refresh` are defined but not yet produced.

### Client → server

Binary frames (see [chunk framing](#chunk-framing)). Text frames:

```json
{ "type": "auth_refresh", "access_token": "<new>" }
```

### Chunk framing

```
[sequence_index: u32 BE][payload_length: u32 BE][flags: u8][payload]
```

`flags`: `0x01` audio, `0x02` end-of-stream. A single binary WS message may batch multiple
frames. Audio is 16 kHz mono 16-bit PCM.

## Session management (planned)

### `POST /v1/live-sessions`

```json
// request
{ "language": "en", "rolling_correction": { "window_lifetime": 30 } }
// response
{
  "session_id": "…",
  "access_token": "…",
  "access_token_expires_at": "…",
  "refresh_token": "…",
  "refresh_token_expires_at": "…"
}
```

### `POST /v1/live-sessions/{session_id}/submit-for-processing`

```json
// request
{ "job_config": { "webhook_url": null, "escalation_width": 1 } }
// response (session open → queued_at_close)
{ "status": "queued_at_close" }
// response (session closed → job fires immediately)
{ "status": "submitted", "job_id": "…" }
```

### `POST /v1/auth/refresh`

```json
{ "refresh_token": "…" }  →  { "access_token": "…", "refresh_token": "…" }
```

### `POST /v1/fallback-ingest/{session_id}/chunks`

Raw framed binary body, `Authorization: Bearer`. `200` = durably accepted; `401` = bad token.

## Token format

`base64url(payload).hex(hmac_sha256(payload))` — signed, not encrypted. Payload:
`{session_id, exp, token_type}` where `token_type` is `"access"` (2h) or `"refresh"` (24h).
The signing key is `SAP_AUTH_SECRET` (fail-closed in production).

## Batch pipeline cross-reference

Once a session is submitted, the recording is processed by the asynchronous batch pipeline —
see [docs/api.md](api.md) for the `POST /v1/transcriptions` contract.
