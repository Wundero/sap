# Live Transcription Architecture

> **Status**: fully implemented. The streaming ASR services
> (`asr-live-fast-en`, `asr-live-fallback`), the shared protocol crates
> (`sap-live-core`, `sap-auth`), the gateway (`live-gateway`),
> `fallback-ingest`, and `live-correction-worker` are all implemented and
> Dockerized. Session management, submit-for-processing, auth refresh, rolling
> correction, and multi-stream/multi-channel recording are wired end to end.

## Overview

The live system streams audio over a WebSocket, returns partial and final
transcripts in real time, applies rolling correction at turn boundaries, and
hands the session recording to the asynchronous batch pipeline on submit.

```
 client ── WebSocket ──► live-gateway ──► asr-live-fast-en   (fast tier, per-language)
    │                        │     │
    │                        │     └────► asr-live-fallback  (fallback tier, multilingual)
    │                        │
    │                        ├── dual-tee: write recording to shared volume
    │                        ├── turn detection / language routing (per turn)
    │                        └── correction relay (Redis pub/sub)
    │
    └── (multi-stream) each connection is one stream; a session holds many
```

Every session may carry multiple WebSocket connections (streams), and every
stream may carry multiple channels. The unit of identity for ordering,
recording, and attribution is the track `(stream_id, channel_index)`.

## Services

| Service | Role | Port | Endpoints |
|---|---|---|---|
| `live-gateway` | Session API, WS streaming, routing, recording, handoff | 3100 (default) | `/health`, `POST /v1/live-sessions`, `GET /v1/live-sessions/{id}`, `GET /v1/live-sessions/{id}/stream`, `POST /v1/live-sessions/{id}/submit-for-processing`, `POST /v1/auth/refresh` |
| `asr-live-fast-en` | Fast-tier English streaming ASR (sherpa-onnx Zipformer) | 8080 (host 8005) | `/stream`, `/health` |
| `asr-live-fallback` | Multilingual fallback streaming ASR (sherpa-onnx) | 8080 (host 8004) | `/stream`, `/health` |
| `live-correction-worker` | Rolling correction: re-decodes trailing windows with `asr-primary` | n/a (worker) | subscribes `session:*:turns`, publishes `session:{id}:corrections` |
| `fallback-ingest` | HTTP fallback chunk ingestion | 8080 (host 8003) | `POST /v1/fallback-ingest/{session_id}/chunks`, `/health` |

Both ASR tiers speak one protocol: binary chunk frames in, JSON events out.
They are the two language-routing tiers, selected per turn by the gateway.

## Chunk framing (client to server)

Each WebSocket **binary** message carries one or more frames:

```
[sequence_index: u32 BE][payload_length: u32 BE][flags: u8][channel_index: u8?][payload]
```

The fixed header is 9 bytes. When `flags` has bit `0x04` (`FLAG_HAS_CHANNEL`)
set, a `channel_index: u8` byte follows at offset 9, making the header 10 bytes;
`payload_length` counts payload bytes only, excluding the channel byte. Frames
without the channel flag are V1 frames and parse as channel `0`.

Flags:

| Bit | Name | Meaning |
|---|---|---|
| `0x01` | `FLAG_AUDIO_CHUNK` | Audio chunk. |
| `0x02` | `FLAG_END_OF_STREAM` | End-of-stream marker (may combine with audio). |
| `0x04` | `FLAG_HAS_CHANNEL` | A `channel_index` byte follows the flags byte. |

Payload is 16 kHz mono 16-bit little-endian PCM.

Each `(stream_id, channel_index)` track carries its own monotonic
`sequence_index`. Chunks are deduplicated and reordered per track; the ack
watermark advances only on contiguous advancement, and is the highest contiguous
sequence index plus one (see [Ordering and acks](#ordering-and-acks)).

## Multi-stream, multi-channel model

A **track** is `(stream_id, channel_index)`. `stream_id` is a server-assigned,
per-session, monotonic decimal string: the first WebSocket connection to a
session gets `"0"`, the next `"1"`, and so on. `channel_index` is the
zero-based channel carried in the frame (default `0`).

```
 session ──┬── stream "0" ──┬── channel 0  ── track (0, 0)
           │                └── channel 1  ── track (0, 1)
           └── stream "1" ──┬── channel 0  ── track (1, 0)
                            └── channel 1  ── track (1, 1)
```

- **Recording path**: each track is written to
  `<shared_volume_root>/live/{session_id}/{stream_id}/{channel}.raw`.
- **Session close**: a session closes only when **all** of its WebSocket streams
  disconnect. When the last connection drops, the gateway finalizes every
  track, writes the manifest, closes the session state, and fires any pending
  handoff.
- **Per-stream finalization**: each disconnected stream finalizes its own
  in-flight turns (`turn_pipeline.end_stream`), even while other streams remain
  connected.

### Manifest

On session finalization the gateway writes
`live/{session_id}/manifest.json`:

```json
{
  "session_id": "<uuid>",
  "streams": [
    {
      "stream_id": "0",
      "channels": [
        { "channel": 0, "file": "live/{session_id}/0/0.raw", "start_offset_seconds": 0.0 },
        { "channel": 1, "file": "live/{session_id}/0/1.raw", "start_offset_seconds": 0.05 }
      ]
    },
    { "stream_id": "1", "channels": [ ... ] }
  ]
}
```

Streams appear in first-seen order; channels appear in first-seen order within a
stream. `start_offset_seconds` is each track's offset from the session epoch
(see below).

## Cross-stream alignment

The default alignment strategy is server-side **receive-time anchoring**
(`SessionTimeline` in `live-gateway/src/timeline.rs`). When a track's first chunk
arrives, the gateway records that instant. The earliest-arriving track across
the whole session is the epoch (offset `0`); every other track's
`start_offset_seconds` is its first-seen instant relative to that epoch.

The `live.time_alignment` config selects the strategy. Its two values are
`receive_time` (default) and `client_timestamp`. The current frame format carries
no client timestamp, so `client_timestamp` degrades to receive-time; it is kept
as a config seam for a future framing amendment.

This alignment feeds the handoff, which assembles one aligned multi-channel WAV
(see below).

## Ordering and acks

`live-gateway/src/chunk_handler.rs` keeps per-track reorder state. Incoming
frames are inserted into a pending map keyed by sequence index. A contiguous run
starting at the track's watermark is flushed in order; the watermark advances to
the next expected sequence index. Duplicate or already-flushed frames are
ignored.

A per-channel `ack` event is sent only when the watermark advances, carrying
`stream_id`, `channel`, and the new `watermark` (highest contiguous sequence
index plus one). A gap in the sequence holds back the ack until the gap fills.

## Dual-tee forwarding

Each ordered chunk is dual-teed:

1. **Recording**: appended to the track's `.raw` file on the shared volume.
2. **ASR**: handed to the turn pipeline, which runs VAD turn detection and feeds
   the audio to the selected model.

## Per-turn routing

`live-gateway/src/turn_pipeline.rs` plus `model_router.rs`:

- The turn detector (earshot VAD) segments audio into turns per track.
- At turn start, the gateway drains a short LID buffer and runs language
  identification.
- `ModelRouter::select_model` routes the turn: if LID produced a language with
  confidence at or above `min_lid_confidence` and that language has a fast-tier
  entry, the turn goes to the fast model; otherwise it goes to the fallback
  model.
- Missing LID, low confidence, unknown language, and a failed fast-model
  connection all degrade to the fallback model.
- Partial and final text events from the model are re-tagged with the track's
  `stream_id` + `channel` and broadcast to the session's clients.

```
 turn start ──► LID ──► select ──┬── fast model (per-language) ──► partial/final text
                                  └── fallback model (multilingual)
```

## Rolling correction

`live-correction-worker` subscribes to `session:*:turns`. When a turn ends, the
gateway publishes a `TurnMessage` to `session:{id}:turns`. The worker
accumulates turns per `(session, stream, channel)` track and fires a correction
window when the configured threshold is reached (`window_lifetime` cumulative
duration, or `turn_count`). Firing happens only at turn boundaries.

For each triggered window the worker:

1. Extracts the window's audio from the track recording.
2. Re-transcribes it with `asr-primary` (vLLM-served Qwen3-ASR).
3. Diffs the accurate text against the fast-tier text (edit alignment).
4. Publishes a `CorrectionMessage` to `session:{id}:corrections`.

The gateway's `CorrectionRelay` PSUBSCRIBEs to `session:*:corrections` and
relays each parseable message to the owning session's clients as a
`LiveEvent::Correction`. Trigger state is persisted per track
(`correction:{track_key}:trigger`) so accumulation survives worker restarts, and
a short `SET NX EX` lock prevents two workers from correcting the same window.

Rolling correction is configured per session at creation time (`rolling_correction`
in the create-session request), default disabled.

## Session lifecycle

`SessionState` (`sap-live-core/src/types.rs`) has five variants:

```
 open ──► closed ──┬──► submitted ──► async pipeline (job_id)
                   └──► expired (reaper retention sweep)
 open ──► awaiting_close_and_process ──► submitted (auto-fire on close)
```

Legal transitions (enforced atomically with Redis `WATCH`/`MULTI`/`EXEC` in
`live-gateway/src/state_machine.rs`):

- `open` -> `closed`
- `open` -> `awaiting_close_and_process`
- `awaiting_close_and_process` -> `submitted`
- `closed` -> `submitted`
- `closed` -> `expired`
- `submitted` -> `expired`

A submit while `open` stores a handoff config and pre-allocates a `job_id`,
transitioning the session to `awaiting_close_and_process`; on close the handoff
auto-fires. A submit while `closed` enqueues the job immediately. The reaper
(`live-gateway/src/reaper.rs`) sweeps closed-but-unsubmitted sessions after
`unclaimed_session_ttl_seconds` (default 3600, validated to `[3600, 86400]`).

## Handoff to the async pipeline

`live-gateway/src/handoff.rs` turns the recorded tracks into a single WAV for the
async pipeline:

- A multi-track session (manifest present) is combined into one N-channel WAV,
  aligned by each track's `start_offset_seconds` (shorter tracks zero-padded).
- A legacy single-track session (`recording.raw`, no manifest) becomes a mono
  WAV.
- The job record gains `manifest_path` (the manifest file path when present),
  plus `source = "live_session"` and `session_id` observability fields.
- The job is enqueued to `q:preprocess` with the WAV path.

The live handoff mirror stays V1: its request fields are
`num_speakers` (a plain `u32`, mapped to `{min,max}` with both bounds equal),
`keyterms` (plain strings), `language`, `webhook_url`, escalation/SNR/QA knobs,
and `speaker_source`. V2-only knobs (prompt, find/replace, mode,
`filter_filler_words`, `speaker_labels`, `replace_labels_in_transcript`,
`channel_speakers`) are left at their defaults.

## Auth

`crates/sap-auth` mints and validates HMAC-SHA256 tokens:

- **Access token**: `sap_at_v1.<base64url payload>.<base64url HMAC>`. Payload is
  `{ "session_id": "...", "exp": ..., "iat": ... }`. Stateless, default TTL 2h.
- **Refresh token**: `sap_rt_v1.<64 hex chars>`, an opaque 32-byte random value
  stored in Redis under `refresh_token:{hex}` with TTL (default 24h).
  Non-rotating: the same refresh token remains valid until its TTL expires.

The WebSocket is authorized via `?access_token=`; the token's `session_id` is
cross-checked against the URL path, and the session must exist in state `open`.
`submit-for-processing` uses `Authorization: Bearer <access_token>`. The
`/health` and model-service endpoints are public.

See [docs/live-api.md](live-api.md) for the full endpoint and event reference.

## Known spec/code discrepancies

- PRD §7 uses `{"type":"partial"}`/`{"type":"final"}`; the code serde tags are
  `partial_text`/`final_text`.
- PRD correction spans use word timestamps (`from_word_ts`, `to_word_ts`); the
  code `CorrectionSpan` uses char offsets (`start_char`, `end_char`, `old_text`,
  `new_text`).
- Rolling correction is now a per-session create-time option (default disabled),
  validated at the gateway: `window_lifetime` requires `window_lifetime_seconds`
  in `[15, 900]`; `turn_count` requires `turn_count` in `[5, 50]`. The mode
  parameters are mutually exclusive.

## Related specifications

- [prds/live-transcription-v2.md](../prds/live-transcription-v2.md): live transcription V2 PRD.
- [prds/live-transcription-prd.md](../prds/live-transcription-prd.md): original live transcription PRD.
- [plans/19-live-multi-stream.md](../plans/19-live-multi-stream.md): live multi-stream implementation plan.
