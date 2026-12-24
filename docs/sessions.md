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

`GET /v1/sessions/{id}/transcript` returns the session status, final job id, latest final
transcript, and latest provisional transcript. Either transcript is `null` while unavailable.

## Provisional transcripts

For `draft_mode = "server"`, the WebSocket accumulates committed chunks and, at most once
per 500 ms, decodes audio with `ffmpeg` to 16 kHz mono PCM, transcribes only the new
500 ms+ segment since the previous window, offsets its timestamps, appends it to the
provisional transcript, and publishes the updated transcript. Previously transcribed audio
is not re-sent to ASR. It is stored in Postgres and sent
as:

```json
{"type": "transcript", "transcript": { "status": "provisional", "...": "..." }}
```

A reconnect reconstructs the audio from stored chunks. Closing schedules the final job;
when its final transcript is stored, prior provisional transcripts for the session are
marked `superseded`. In `draft_mode = "client"`, the server does not generate live
transcripts; clients supply their own display and opt-in draft annotations.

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

Closing a session creates one job per `(stream_id, channel_index)` that has audio. Each
job assembles its chunks in sequence order into
`sessions/{session}/streams/{stream}/{channel}/final`, records the resulting audio object,
and queues transcription in the same job. Every stream/channel must have contiguous
sequences starting at zero.

`GET /v1/sessions/{id}/transcript` returns `transcripts` entries tagged with `stream_id`
and `channel_index`, plus `transcript` as the first entry for single-stream clients.

## Current limits

- Assembly requires each stream/channel sequence to start at zero; gaps fail the attempt.
- After assembly, chunk objects and metadata are deleted because the assembled audio object
  is the retained source.
- Each live connection uses a persistent streaming `ffmpeg` decoder to produce new PCM
  without re-decoding the accumulated container. Only unprocessed PCM and a temporary disk
  spool for encoded input are retained; reconnect replay skips already-transcribed audio.
- Non-live decoding uses Symphonia/Opus plus Rubato resampling with ffmpeg fallback.
- Draft ranges are now validated against the decoded duration of committed audio and its
  stream/channel, but they are still not used as hints by the final transcription pass.
- `ffmpeg` must be installed wherever the API role processes live audio.
- There is no authentication or per-session quota yet.
