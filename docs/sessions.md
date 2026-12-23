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

`GET /v1/sessions/{id}` returns the destination, draft mode, and open/closed status.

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

## Current limits

- Chunks are stored but final audio assembly and scheduling of the final processing pass
  are not implemented yet.
- Sequence gaps are not checked yet; assembly must reject them when added.
- There is no authentication or per-session quota yet.
- Draft ranges are not checked against decoded audio duration until audio assembly and
  decoding exist.
