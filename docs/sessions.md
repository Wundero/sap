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

`GET /v1/sessions/{id}` returns the destination, draft mode, status, and
`track_relationships`; it also includes `final_job_id` after the session has been closed
with audio.

- `POST /v1/sessions` and `POST /v1/recordings` accept an optional `track_relationships`
  array of `{ "local": { "stream_id", "channel_index" }, "remote": { "stream_id",
  "channel_index" } }` pairs and echo that declared array in their create responses and
  session/recording snapshots. Declaring a pair enables conservative post-transcription echo
  marking for that local track; see
  [transcripts](transcripts.md#two-track-echo-removal). Omitted or undeclared recordings
  (including single-track and stereo-room recordings) are unchanged.

`GET /v1/sessions/{id}/transcript` returns the session status, final job id, latest final
transcript, and latest provisional transcript. Either transcript is `null` while unavailable.

## Provisional transcripts

For `draft_mode = "server"`, each `(stream_id, channel_index)` track has its own streaming
decoder, spool, processed-sample position, and provisional transcript. Audio is decoded to
16 kHz mono PCM and sent as raw PCM chunks to a stateful streaming ASR model (configured
separately from the final-pass worker models; see
[platform configuration](platform-configuration.md)). The model keeps context across
chunks and emits cumulative partial text, which replaces the current provisional utterance
instead of duplicating it. Without a configured live streaming model the legacy
`Transcriber` request/response path remains available as a fallback.

Provisional updates are stored in Postgres per track with the exact number of processed
16 kHz samples and sent as:

```json
{
  "type": "transcript",
  "stream_id": 0,
  "channel_index": 0,
  "transcript": { "status": "provisional", "...": "..." }
}
```

Chunks from different streams or channels never share a decoder or transcript. A reconnect
reconstructs each track from its stored chunks and provisional transcript, skips exactly
its persisted `processed_samples` position (without the former 1,000,000 ms cap), and
replays the remaining unprocessed PCM into a fresh model stream, so text is neither
repeated nor lost. `GET /v1/sessions/{id}/transcript` includes `provisional_transcripts`
with one entry per track. Closing schedules the final job; when its final transcript is
stored, prior provisional transcripts for the session are marked `superseded`. In
`draft_mode = "client"`, the server does not generate live transcripts; clients supply
their own display and opt-in draft annotations.

### Latency benchmark

The repeatable streaming latency benchmark lives in `sap-asr-eval`:

```bash
cargo run -p sap-asr-eval -- live-bench \
  --audio speech.wav --url ws://127.0.0.1:8084/stream --language en \
  --chunk-ms 100 --realtime --json --output report.json
```

It sends paced 16 kHz mono PCM chunks to a streaming model, measures send-to-first-text
latency per chunk, reports p50/p95/max, and fails unless p95 is within the 1,000 ms
good-network target and max is within the 5,000 ms hard ceiling. Use `--token` or
`SAP_INTERNAL_TOKEN` when the model service requires the shared bearer token.


## Rolling correction

Sessions can opt into rolling correction by passing `rolling_correction` when creating a
session or recording (or embedding the same object in `policy`):

```json
{
  "rolling_correction": {
    "enabled": true,
    "mode": "window_lifetime",
    "window_lifetime_seconds": 30
  }
}
```

- `window_lifetime` triggers after completed turns accumulate at least
  `window_lifetime_seconds` of speech. It defaults to 30 seconds and accepts 15 through
  900 seconds.
- `turn_count` triggers every N completed turns. `turn_count` is required and accepts 5
  through 50.
- The two mode fields are mutually exclusive and invalid configurations are rejected
  with HTTP 400. Rolling correction is off by default.

Live turns are whole utterances emitted by the provisional transcript. Completed turns
accumulate durably in Postgres until the configured threshold fires; a triggered window
always begins and ends on utterance boundaries and never cuts a turn in half. A single
long turn triggers only at its own end. Each window is re-transcribed by a worker through
the higher-accuracy primary ASR model configured for the deployment, using audio decoded
from the stored session chunks in the session's configured destination.

Correction spans reference the stable utterance ID and word IDs from the fast transcript,
along with word indices and timestamps. Spans are emitted as durable `correction` recording
events ordered after the transcript events they amend, so they replay across WebSocket
reconnects and via `GET /v1/recordings/{id}/events?after=...`. A window whose session
already has a final transcript is skipped and never writes a correction event, so a late
correction cannot overwrite the final transcript. An unavailable or slow model degrades
to a skipped window and does not affect live transcription.

The client SDK (`LiveRecordingController` and `RecordingObserver`) keeps the latest
provisional transcript with correction events applied and ignores corrections once a
final transcript is present. `applyCorrection` is also exported for custom clients.
Correction worker concurrency can be capped with `SAP_ROLLING_CORRECTION_CONCURRENCY`
(default 1) to bound background GPU load.

## WebSocket

Connect to `/v1/sessions/{id}/stream`. The connection is the live input path, not a
durable session lifetime: disconnecting does not close the session.

Binary messages carry one checked audio chunk:

```
[stream_id: u16][channel_index: u16][sequence_index: u64]
[payload_length: u32][sha256: 32 bytes][encoded audio bytes]
```

All integers are big-endian. The server validates the SHA-256 digest, requires the next contiguous sequence (duplicates with identical content are acknowledged idempotently; conflicting content and gaps are rejected), stores the chunk in the configured destination, and replies with `chunk_ack` carrying `watermark` and `bytes_acked`. The same parser and storage path serves `POST /v1/recordings/{id}/chunks` as the HTTP fallback.

A new connection receives `{"type":"snapshot","recording":...}` containing current upload progress and the next sequence to send. The `/v1/sessions/{id}/stream` endpoint delegates to the recording stream and creates a linked recording if needed.

Text messages are JSON objects:

```json
{"type": "draft", "draft": {
  "stream_id": 0, "channel_index": 0,
  "start_ms": 0, "end_ms": 1500,
  "text": "text from an on-device model"
}}
```

Draft messages may include a stable `draft_id` and monotonically increasing `revision`; only newer revisions replace stored content. The server replies `draft_ack` with `applied`, or an error if the session is closed or did not opt into client drafts. Drafts are untrusted annotations: text is bounded at 4096 characters and ranges must be validated against committed audio, but they are never final transcripts and must never be passed to agent or tool calls. With policy `draft_hints: true`, final processing may pass bounded drafts to ASR backends that accept hints; invalid or unsupported hints never fail the job.

```json
{"type": "close"}
```

This closes the session and replies `closed`.

On graceful server shutdown, live recording, session, events, and conversation streams receive:

```json
{
  "type": "error",
  "code": "server_shutting_down",
  "message": "server is shutting down; reconnect to resume",
  "fatal": true,
  "reconnect": true
}
```

The server then closes the WebSocket. Chunks are acknowledged only after they are durably stored, so reconnecting and resuming from the acknowledged watermark loses no acknowledged audio.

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
- Live connections decode with Symphonia/Opus plus Rubato resampling; ffmpeg is used as
  fallback on decode failure. Only unprocessed PCM and a temporary disk spool for encoded
  input are retained; reconnect replay skips exactly the persisted processed samples.
- The live streaming protocol currently carries text without word-level timestamps; the
  provisional transcript uses audio offsets for utterance bounds.
- Live model latency targets require a real streaming model/GPU deployment; the benchmark
  only enforces them when run against that deployment.
- Draft ranges are validated against the decoded duration of committed audio and its
  stream/channel. With policy `draft_hints: true`, matching part drafts are passed as
  bounded, best-effort hints to final transcription backends that accept them.
- `ffmpeg` must be installed wherever the API role processes live audio.
- There is no authentication or per-session quota yet.
