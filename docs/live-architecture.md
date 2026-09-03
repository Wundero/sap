# Live Transcription Architecture

> **Status**: partially implemented. The streaming ASR services (`asr-live-fast-en`,
> `asr-live-fallback`) and the shared protocol crates (`sap-live-core`, `sap-auth`) are
> implemented and Dockerized. The gateway-side services (`live-gateway`,
> `fallback-ingest`, `live-correction-worker`) are **stubs** and their endpoints
> (`POST /v1/live-sessions`, submit-for-processing, auth refresh) are specified but not yet
> implemented (plans 12–16).

## Overview

The live system streams audio over a WebSocket, returns partial/final transcripts in
real time, and optionally hands the session off to the asynchronous batch pipeline for
final processing.

```
 client ── WebSocket ──► live-gateway ──► asr-live-fast-en   (fast tier, e.g. English)
                            │     │
                            │     └────► asr-live-fallback  (fallback tier, multilingual)
                            │
                            ├── dual-tee: write recording to shared volume
                            └── turn detection / language routing (per turn)
```

## Implemented today

### Shared protocol crates

- **`sap-live-core`** — session types (`SessionId`, `SessionState`), WebSocket event types
  (`LiveEvent`), and binary chunk framing.
- **`sap-auth`** — HMAC-SHA256 signed access/refresh tokens + Bearer middleware.

### Streaming ASR services

| Service | Model | Port | Events emitted |
|---|---|---|---|
| `asr-live-fast-en` | zipformer-en (sherpa-onnx) | 8080 (host 8005) | `partial_text`, `final_text`, `ack` |
| `asr-live-fallback` | funasr-mlt-nano (sherpa-onnx) | 8080 (host 8004) | `partial_text`, `final_text`, `turn_end` |

Both speak an identical protocol: binary chunk frames in, JSON events out. They are the two
language-routing tiers, but no router is wired to them yet.

## Chunk framing (client → server)

Each WebSocket **binary** message carries one or more frames:

```
[sequence_index: u32 BE][payload_length: u32 BE][flags: u8][payload bytes]
```

`flags`: `0x01` audio chunk, `0x02` end-of-stream. Payload is 16 kHz mono 16-bit PCM.

## Session lifecycle (target)

Specified in `plans/12` + `prds/live-transcription-prd.md` §5; not yet implemented:

```
open ──► closed ──┬──► submitted ──► batch pipeline (job_id)
                  └──► expired (retention sweep, TTL)
open ──► awaiting_close_and_process (submit requested while still open; fires on close)
```

`SessionState` in `sap-live-core` has four variants: `open`, `closed`,
`awaiting_close_and_process`, `expired`.

## Dual-tee recording (target)

Each chunk is concurrently (1) routed to ASR and (2) appended to the session recording on
the shared volume (`/data/audio/live/{session_id}/recording.raw`). Chunks are reordered by
`sequence_index` (`sap-live-core::chunk::reorder_chunks`), deduplicated, and flushed in
contiguous runs. Recording becomes the input to the batch pipeline when the session is
submitted.

## Language routing (target)

Per-turn: buffer ~1s of audio, run LID/VAD to detect a turn boundary, route the turn to
`asr-live-fast-en` (fast-tier language set, admin config `live.fast_languages`) or
`asr-live-fallback`. Both tiers present the same chunk-in/event-out interface.

## Rolling correction (target)

`live-correction-worker` re-transcribes a trailing audio window with the primary ASR at
turn boundaries, diffs against the fast-tier text (ROVER-style edit alignment), and
publishes `correction` events. Configured via `rolling_correction` (window-lifetime or
turn-count). Specified only; the service is a stub.

## Auth (target)

`POST /v1/live-sessions` returns `access_token` (2h) + `refresh_token` (24h). The WebSocket
is authorized via `?access_token=` (query) or `Authorization: Bearer`. In-band
`auth_refresh` messages rotate the access token over the open socket. Token minting/validation
is implemented (`sap-auth`); the HTTP endpoints are not.

## Dockerfile status

| Service | Dockerfile | In compose/stack |
|---|---|---|
| asr-live-fast-en | ✅ | ✅ |
| asr-live-fallback | ✅ | ✅ |
| live-gateway | ❌ | ❌ |
| fallback-ingest | ❌ | ❌ |
| live-correction-worker | ❌ | ❌ |

## Known spec/code discrepancies

- PRD §7 uses `{"type":"partial"}`/`{"type":"final"}`; the code serde tags are
  `partial_text`/`final_text`.
- PRD correction spans use word timestamps (`from_word_ts`, `to_word_ts`); the code
  `CorrectionSpan` uses char offsets (`start_char`, `end_char`, `old_text`, `new_text`).
- `RollingCorrectionConfig` code default is `enabled: true, window 60s`; the PRD default is
  `enabled: false, window 30s`.

See [docs/live-api.md](live-api.md) for the event schemas and endpoint reference.
