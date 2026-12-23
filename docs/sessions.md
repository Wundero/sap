# Session streaming and client drafts

Sessions keep live input state in Postgres and audio chunks in the configured audio
destination, so a connection may be replaced by another API process.

## Create and inspect

`POST /v1/sessions`

```json
{
  "destination": "local",
  "draft_mode": "client",
  "policy": {"language": "en"}
}
```

- `destination` defaults to the configured default and must exist on every API process
  that may accept the session.
- `draft_mode` defaults to `server`. A session must explicitly choose `client` before
  the server accepts draft annotations.
- The response includes `id` and the relative `stream_url`.

`GET /v1/sessions/{id}` returns the destination, draft mode, status, and final job id once
the session has been closed with audio.

`GET /v1/sessions/{id}/transcript` returns the session status, final job id, and the latest
final transcript produced by that job (or `null` while it is unavailable).

## WebSocket

Connect to `/v1/sessions/{id}/stream`. The connection is the live input path, not a
durable session lifetime: disconnecting does not close the session.

Binary messages carry one audio chunk:

```
[stream_id: u16 big-endian][channel_index: u16][sequence_index: u64][encoded audio bytes]
```

The server stores each accepted chunk under the session prefix in its configured
destination, records its key and size in Postgres, and replies with `chunk_ack`.
Repeating an already stored sequence is acknowledged without writing again.

Text messages are JSON objects:

```json
{"type": "draft", "draft": {
  "stream_id": 0, "channel_index": 0,
  "start_ms": 0, "end_ms": 1500,
  "text": "text from an on-device model"
}}
```

The server replies `draft_ack`, or an error if the session is closed or did not opt into
client drafts. Drafts are untrusted annotations: text is bounded at 4096 characters and
ranges must be ordered, but it is never a final transcript and must never be passed to
agent or tool calls.

```json
{"type": "close"}
```

This closes the session and replies `closed`.

## Closing and final processing

Closing a session creates one job. Its first work item assembles the chunks in sequence
order into `sessions/{session}/final` in the session destination, then atomically records
the resulting audio object and queues transcription in the same job. A sequence gap or a
multi-stream/multi-channel session fails assembly for now; multi-stream assembly is not
implemented.

## Current limits

- Assembly currently accepts only one `(stream_id, channel_index)` combination with
  contiguous sequences starting at zero.
- Draft ranges are still stored before decoded-audio validation and are not used by the
  final transcription pass yet.
- There is no authentication or per-session quota yet.
