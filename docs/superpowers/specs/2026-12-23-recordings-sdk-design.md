# Recordings API and Client SDK Design

## Intent

Make recordings the primary app-facing resource for capturing, uploading, observing, transcribing, replaying, and deleting audio. Keep framework-neutral SDK controllers in `@sam-audio/client-sdk`, add a thin React binding package, and support opt-in on-device provisional transcription through a model registry with server-hosted model proxying.

The server's final transcript is always authoritative. Local models and client drafts are untrusted annotations used for quick display and optional final-processing hints.

## Recording resource

A recording composes the existing durable session, audio, job, and transcript records. It owns identity, source metadata, lifecycle, deletion, and event ordering. It does not introduce another audio store or transcript format.

A recording has parts keyed by `(stream_id, channel_index)`. An uploaded file is one part. A live multichannel recording may have several.

Statuses:

- `recording`: live input is open.
- `uploading`: a file recording has not been finalised.
- `processing`: input is closed and processing is active.
- `ready`: every part has a final transcript.
- `partial`: no processing is active, some parts have finals, others failed.
- `failed`: no processing is active and no part has a final.

Per-part statuses are `awaiting_upload`, `uploading`, `processing`, `ready`, and `failed`.

## HTTP API

- `POST /v1/recordings`: create a live or upload recording. A live recording creates an open session internally; an upload recording creates a session that accepts audio until finalised.
- `GET /v1/recordings`: cursor-paginated summaries, newest first.
- `GET /v1/recordings/{id}`: metadata, recording/part status, upload progress, and active job ids.
- `DELETE /v1/recordings/{id}`: cancel/delete the recording and retained data; idempotent, vanished afterwards.
- `GET /v1/recordings/{id}/audio`: stream one part with byte-range support.
- `GET /v1/recordings/{id}/transcript`: current transcript per part plus current client drafts.
- `GET /v1/recordings/{id}/transcript/revisions`: final transcript history only.
- `POST /v1/recordings/{id}/transcriptions`: start another final processing run with optional policy; `409` while input is open.
- `GET /v1/recordings/{id}/events`: durable events after a cursor, used by WebSocket event clients.
- `POST /v1/recordings/{id}/chunks`: HTTP upload transport equivalent to a binary WebSocket chunk.

Provisional transcript updates replace the current display and carry a sequence for discarding stale updates; they are not retained in revision history.

Draft annotations use a stable client-owned `draft_id` and monotonically increasing `revision`. The server stores only the latest revision for each id, validates its range against committed audio, and broadcasts the current draft to observers. Draft policy `use_for_final` defaults to false. When enabled, final processing passes bounded drafts as best-effort hints to backends that accept them; invalid or unsupported hints never fail final processing and never become final transcript text.

## Recording stream

`/v1/recordings/{id}/stream` is a WebSocket carrying upload input and recording events. On connect the server sends a snapshot containing status, current transcripts, current drafts, the last event cursor, and per-part upload progress/next expected sequence.

Binary chunks use a fixed header:

- `stream_id: u16`, `channel_index: u16`, `sequence_index: u64`, `payload_length: u32`, SHA-256 checksum (`32` bytes), followed by payload bytes.

The server validates the checksum and sequential order before storing. Duplicate previously accepted sequence/checksum is idempotently acknowledged; conflicting bytes are rejected. Progress means contiguous acknowledged sequences and bytes. File recordings declare total size at creation and provide a whole-file SHA-256 when finalised. Assembly verifies the whole-file checksum when present.

WebSocket and HTTP use the same chunk validation, storage, acknowledgement, and resume state. An HTTP failure never advances server progress. The SDK retains local chunks until durable acknowledgement and can resume from server progress.

Transcript and status changes are durably numbered per recording. Reconnecting after a cursor replays missed changes; the snapshot recovers current state. Upload progress is carried by acknowledgement and snapshot rather than event replay.

## Sessions consistency

Session creation and streaming use the same recording lifecycle service. A session created through the legacy endpoint gets a linked recording. `/v1/sessions/{id}/stream` delegates to the recording stream implementation, and `/v1/audio` uploads publish a recording before creating a job. Existing conversation internals may continue to use sessions, but they see the same upload and transcript behaviour.

## Local transcription

The SDK has a model registry with language, quality, capability, size, licence, and adapter metadata. Built-in entries:

- Cactus Whistle: default fast model, en/fr/es plus four more languages, automatic language detection.
- Moonshine Tiny Streaming and Small Streaming: English/Spanish specialised accuracy tiers.
- Parakeet TDT 0.6B v3 via `parakeet.js`/ONNX Runtime Web: optional desktop/high-quality tier, 25 languages with detection.

Selection is automatic: known language uses the best model for profile/device; unknown language uses Whistle detection and stays on Whistle for that recording. Explicit model selection is allowed. Capability/load/runtime failure falls back to the fast model and then to server live transcription. Local transcription is opt-in per recording. Models load lazily and unload at session end.

Custom providers normalise PCM, encoded MediaRecorder streams, or file/ReadableStream inputs into timed 16 kHz mono PCM frames. Providers may return completed text or stream partial/final text for a range. Drafts are submitted only after their range is committed.

## Model proxy

The server exposes a model manifest and byte proxy. A model descriptor names upstream URLs and SHA-256 checksums. The server downloads once, verifies checksums, caches files under a configured cache directory, and serves bytes with content length, ETag, and range support. The SDK defaults to the proxy when configured, with direct upstream URLs as an explicit alternative. Proxy downloads never expose credentials or audio.

## SDK packages

- `@sam-audio/client-sdk` remains framework-neutral. Recording controllers expose `getState()`, `subscribe()`, and async actions. A credential-provider seam supplies headers/tickets; server auth enforcement is deferred.
- `@sam-audio/client-sdk-react` provides a client provider and hooks (`useRecording`, `useRecordings`) built on the same controllers through `useSyncExternalStore`.

## Non-goals

- Client-side transcript editing.
- Treating local drafts as final transcript data.
- Replacing the server final processing model with browser inference.
- Authentication enforcement; only the SDK seam is added in this pass.
