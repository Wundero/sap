# Phase 19: Live Transcription V2 — Multi-Stream / Multi-Channel Sessions

**Goal**: Implement `live-transcription-v2.md` §4.4: multiple concurrent WebSocket streams per session, each stream carrying one or more audio channels, with per-`(stream_id, channel_index)` turn detection, language routing, live ASR, and recording — plus the required `client-audio-sdk` chunk-framing amendment (channel index) and the recording manifest that the async pipeline consumes on `submit-for-processing`.

**Dependencies**: Phase 12 (session lifecycle + dual-tee + chunk reordering), Phase 13 (turn detection + LID routing), Phase 14 (`submit-for-processing` + retention), Phase 16 (auth), Phase 17 (client SDK chunk framing + fallback ingest), Phase 18 §13.3 (async multi-channel diarization — the manifest hand-off target).

**PRD**: `prds/live-transcription-v2.md`

**Estimated time**: 8–12 hours

---

## Scope — delta from V1 (already built in Phases 12–17)

| Area | V1 (done) | V2 (this phase) |
|---|---|---|
| Session model | one WebSocket per session, keyed by `session_id` | multiple WebSockets, server-assigned `stream_id`; first and fifth structurally identical (§4.4) |
| Chunk framing (`sap-live-core::ChunkFrame`) | `[seq u32][len u32][flags u8][payload]` | add `channel_index` (backward-compatible flag-gated byte) |
| Turn detection / routing / ASR | per-session | per-`(stream_id, channel_index)` pair, independently (§4.4) |
| Recording (dual-tee) | one file per session | one file per `(stream_id, channel_index)` + a **manifest** mapping structure + start timestamps |
| Client events (`sap-live-core::LiveEvent`) | no attribution fields | add `stream_id` + `channel` to every event |
| `submit-for-processing` hand-off | single audio file | manifest-based hand-off to async multi-channel diarization (Phase 18 §13.3) |
| Cross-stream time alignment | — | explicit sync mechanism (Open Question → resolved default, configurable) |

> **Whole-session diarization is authoritative (addendum §4).** The async multi-channel
> diarization this phase hands off to (Phase 18 §13.3) produces the *authoritative*
> whole-session speaker/diarization context that backs the webhook. Per-turn `correction`
> events sent to the client during an active session — including any emitted by Phase 25's
> progressive-delivery mode — may carry provisional, turn-only-context diarization that gets
> silently superseded once this whole-session pass finishes. Do NOT add complexity trying to
> make per-turn diarization "as good as possible": the client-facing live stream is not the
> quality bar that matters (addendum §3, §4).

---

## Architecture Flow (this phase)

```
client SDK (packages/sap-client-sdk)          live-gateway (services/live-gateway)
  ── multi-channel MediaStream             ── WebSocket accept → assign stream_id
  ── frames now carry channel_index          (server-chosen, ack message carries it)
     [seq][len][flags][chan?][payload]       ── demux by (stream_id, channel_index)
                                               ── per (stream, channel):
                                                   turn detect + LID + route (Phase 13)
                                                   dual-tee → record to
                                                     /data/audio/live/{session}/{stream_id}/{channel}.raw
                                               ── events tagged {stream_id, channel}
                                               ── on close: write session manifest.json
submit-for-processing (Phase 14)             ── hand manifest (not a single file) to
                                               async gateway → Phase 18 multi-channel diarization
```

```
POST /v1/live-sessions            [UNCHANGED — Phase 12]
wss://.../v1/live-sessions/{id}/stream?access_token=...
    → on accept: server assigns stream_id (monotonic per session)
    → server → client: { "type": "stream_ack", "stream_id": "...", "watermark": 0 }
    → client → server: binary frames, each: sequence_index + channel_index + payload
    → server → client: events now carry stream_id + channel:
        { "type": "turn_start", "stream_id": ..., "channel": ..., "language": ... }
        { "type": "partial",     "stream_id": ..., "channel": ..., ... }
        { "type": "final",       "stream_id": ..., "channel": ..., ... }
        { "type": "turn_end",    "stream_id": ..., "channel": ... }
        { "type": "correction",  "stream_id": ..., "channel": ..., "spans": [...] }
        { "type": "ack",         "stream_id": ..., "watermark": ... }
```

---

## Task Dependency Graph

```
T1 (chunk framing: channel_index in sap-live-core) ──┐
T2 (client SDK: emit channel_index) ──┐              │
                                      ├──> T3 (stream_id assignment + stream_ack) ──┐
T4 (per-(stream,channel) keying: turn/LID/ASR)  ────────────────────────────────────┤
T5 (per-(stream,channel) recording + manifest)  ────────────────────────────────────┤
                                                                                     ├──> T6 (event schema: stream_id+channel)
T7 (cross-stream time alignment) ────────────────────────────────────────────────────┤
                                                                                     └──> T8 (submit-for-processing manifest handoff)
                                                                                           └──> T9 (E2E tests)
```

Wave 1 (parallel): T1, T2, T4, T5, T7 (all independent; T3/T6 small and can be parallel too).
Wave 2: T3 (needs T1/T2 for ack framing), T6 (needs T4/T5 to have attributed events to emit), T8 (needs T5 manifest).
Wave 3: T9 (needs everything).

---

## Detailed Tasks

### Task 1: Chunk framing — add `channel_index` (Rust)

- **WHERE**: `crates/sap-live-core/src/chunk.rs`
- **HOW**: Extend `ChunkFrame` with `channel_index: u8` (default `0`). Wire format stays byte-compatible for single-channel frames: add flag bit `FLAG_HAS_CHANNEL = 0x04`. When set, an extra `channel_index: u8` byte follows `flags` (before payload); when unset, `channel_index` defaults to `0`. `parse_frame` reads the extra byte only when the flag is set; `reorder_chunks` must group by `channel_index` (reorder within a channel, never across channels). Keep V1 frames (no channel flag) parseable → `channel_index = 0`.
- **Category**: `quick` | Skills: [`programming`]
- **Verify**: `cargo test -p sap-live-core` — parse V1 frame → channel 0; parse flag-set frame → correct channel; reorder doesn't interleave channels; `FLAG_HAS_CHANNEL` roundtrip.

### Task 2: Client SDK — emit `channel_index`

- **WHERE**: `packages/sap-client-sdk/src/` (frame encoder — `encodeFrame`/`chunk.ts` equivalent from Phase 17)
- **HOW**: Amend `client-audio-sdk` §4.2 framing: capture multi-channel audio (`getUserMedia` with `channelCount` / `AudioContext` channel split), tag each encoded chunk with its `channel_index`, set `FLAG_HAS_CHANNEL` on the frame when `channel_index > 0`. Single-channel capture emits V1 frames (flag unset). Keep `sequence_index` monotonic per channel (or globally monotonic — pick per-channel monotonic and document, since reorder is now per-channel). Graceful degradation: browsers without multi-channel capture fall back to mono (channel 0), matching Phase 17's degradation matrix.
- **Category**: `visual-engineering` | Skills: [`frontend`, `programming`]
- **Verify**: `bun test` in `packages/sap-client-sdk` — multi-channel frames carry correct channel_index; mono frames omit flag; encode/decode roundtrip against the Rust `parse_frame` contract.

### Task 3: `stream_id` assignment + `stream_ack`

- **WHERE**: `services/live-gateway/src/main.rs`, `crates/sap-live-core/src/events.rs`
- **HOW**: On WebSocket accept, the server assigns a `stream_id` (per-session monotonic; no client-chosen id, no "primary" special case). Add `StreamAck { stream_id: String, watermark: u32 }` to `LiveEvent`; server sends it immediately on accept. Session's connection set becomes a map of `stream_id → connection`; all existing session lifecycle (open/closed transitions) counts "any attached stream" the same way Phase 12 counted "the connection".
- **Category**: `quick` | Skills: [`programming`]
- **Verify**: `cargo test -p sap-live-core` — `StreamAck` roundtrip; live-gateway integration — two concurrent connections get distinct `stream_id`s; session stays `open` until *all* streams disconnect.

### Task 4: Per-`(stream_id, channel_index)` turn detection / LID / ASR routing

- **WHERE**: `services/live-gateway/src/main.rs` (turn/LID routing state)
- **HOW**: Key turn state by `(stream_id, channel_index)` instead of session. Each `(stream, channel)` pair runs its own VAD/turn-start/end and LID-based routing (Phase 13) independently — a turn on channel A never gates or waits on channel B. Partial/final text for a given pair flows to the client tagged with that pair's ids. The `Turn` struct (sap-live-core) gains `stream_id` + `channel` fields. This is a direct extension of the per-turn design, not a new detector.
- **Category**: `unspecified-high` | Skills: [`programming`, `debugging`]
- **Verify**: live-gateway integration — simultaneous audio on two channels produces independent turn events attributed to each channel; one channel's silence doesn't suppress the other's turns.

### Task 5: Per-`(stream_id, channel_index)` recording + manifest

- **WHERE**: `services/live-gateway/src/main.rs` (dual-tee recorder)
- **HOW**: Dual-tee writes one file per `(stream_id, channel_index)` at `/data/audio/live/{session_id}/{stream_id}/{channel_index}.raw` (reuse the existing chunk reordering, now per-channel). On session close, write `manifest.json`:
  ```json
  {
    "session_id": "...",
    "streams": [
      { "stream_id": "...", "channels": [
          { "channel": 0, "file": "...", "start_offset_seconds": 0.0 }
      ] }
    ]
  }
  ```
  Each track's start timestamp is relative to session start (see Task 7 for how it's established). This manifest — not a single audio file — is what `submit-for-processing` hands off (Task 8). Async multi-channel diarization (Phase 18 §13.3) already expects a channel-indexed layout.
- **Category**: `unspecified-high` | Skills: [`programming`]
- **Verify**: live-gateway integration — two streams × one channel each produce two files + a manifest with correct structure; one stereo stream produces two channel files under one stream_id.

### Task 6: Event schema — `stream_id` + `channel` on every client event

- **WHERE**: `crates/sap-live-core/src/events.rs`
- **HOW**: Add `stream_id: String` and `channel: u8` to every client-facing `LiveEvent` variant that originates from a `(stream, channel)` timeline (`TurnStart`, `PartialText`, `FinalText`, `TurnEnd`, `Correction`, `Ack`). `AuthRefresh`/`StreamAck` are connection-level and carry `stream_id` only (no `channel`). Keep `#[serde(default)]` so V1 clients parsing V2 events don't break, and V1 events (single-channel, single-stream) are a degenerate case of V2 (`stream_id` of the sole stream, `channel = 0`).
- **Category**: `quick` | Skills: [`programming`]
- **Verify**: `cargo test -p sap-live-core` — roundtrip with new fields; V1-shaped event JSON still deserializes (defaults applied).

### Task 7: Cross-stream time alignment

- **WHERE**: `services/live-gateway/src/main.rs` (a small `timeline.rs` module)
- **HOW**: Resolve the Open Question with a documented default: **server-side receive-time anchoring** — the server stamps each stream's first-chunk receive instant and derives per-stream `start_offset_seconds` relative to the earliest-arriving stream (epoch of session start = first stream's first chunk). This is simple and needs no client cooperation, but is network-jitter-sensitive; make the anchor strategy pluggable and expose a config `live.time_alignment: "receive_time" | "client_timestamp"` for the client-supplied-timestamp alternative. Record the chosen offsets in `manifest.json` (Task 5) so async diarization aligns tracks into one timeline. Document the residual risk (offset drift under asymmetric jitter) in `DISCOVERIES.md`.
- **Category**: `ultrabrain` | Skills: [`programming`, `debugging`]
- **Verify**: live-gateway integration — two streams connecting at different times get offsets matching their receive-time delta; manifest carries correct per-track offsets.

### Task 8: `submit-for-processing` manifest hand-off

- **WHERE**: `services/live-gateway/src/main.rs` (submit handler)
- **HOW**: When a session is submitted (Phase 14), enqueue the async job against the **manifest** instead of a single audio file. The async `gateway`'s `POST /v1/transcriptions` ingestion (Phase 03) is extended to accept a manifest reference (or the manifest is expanded by live-gateway into a multi-channel ingestion request matching Phase 18 §13.3's `channel_speakers`-style layout). Reuse the existing `awaiting_close_and_process` state machine and job-id pre-allocation verbatim — only the "what file" changes. Results retrieval unchanged (async `GET /v1/transcriptions/{job_id}` / webhook).
- **Category**: `unspecified-high` | Skills: [`programming`]
- **Verify**: e2e — submit a multi-stream session → async job runs against manifest → async result segments carry `channel` matching the original streams (Phase 18 §13.3 behavior).

### Task 9: E2E tests

- **WHERE**: `tests/e2e/multi_stream.rs` (NEW)
- **HOW** — scenarios:
  1. **Two concurrent mono streams** → distinct `stream_id`s, independent turn events, two recording files + manifest, `submit-for-processing` yields channel-tagged async result.
  2. **One stereo stream** → one `stream_id`, two channels, per-channel turn events, two channel files, channel-tagged async result.
  3. **Channel independence** → speech on channel A while channel B silent: A emits turns, B emits none; B's silence doesn't block A.
  4. **Backward-compat frame** → V1 (no channel flag) frame parses as channel 0; single-channel session behaves exactly like Phase 12.
  5. **Cross-stream alignment** → two streams offset by N seconds get manifest offsets ≈ N (within tolerance).
  6. **Event attribution** → every `turn_start`/`partial`/`final`/`turn_end`/`ack` carries correct `stream_id` + `channel`.
- **Category**: `deep` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test --test multi_stream` all pass; `cargo test --workspace` green.

---

## Acceptance Criteria

- [ ] `ChunkFrame` carries `channel_index`, flag-gated; V1 frames still parse (channel 0).
- [ ] Client SDK emits `channel_index` for multi-channel capture; mono capture unchanged.
- [ ] Server assigns `stream_id`; `stream_ack` sent on accept; no primary-stream special case.
- [ ] Turn detection, LID, and ASR routing operate independently per `(stream_id, channel_index)`.
- [ ] Dual-tee records one file per `(stream, channel)` + a manifest with per-track start offsets.
- [ ] Every client event carries `stream_id` (and `channel` where timeline-scoped); V1 events remain deserializable.
- [ ] Cross-stream time alignment establishes a shared timeline (documented default + configurable strategy).
- [ ] `submit-for-processing` hands off the manifest; async result preserves channel identity.
- [ ] No regression: single-stream/single-channel session behaves exactly as Phase 12–16.
- [ ] E2E suite (6 scenarios) green; clippy `-D warnings` clean.

## Commit Strategy

Branch: `phase-19-live-multi-stream`

Atomic commits:

1. `feat(sap-live-core): add channel_index to chunk frame (flag-gated, backward-compatible)`
2. `feat(sap-live-core): add stream_id + channel fields to live events and stream_ack`
3. `feat(client-sdk): emit channel_index for multi-channel capture`
4. `feat(live-gateway): assign stream_id and emit stream_ack on accept`
5. `feat(live-gateway): key turn detection/routing/ASR per (stream_id, channel_index)`
6. `feat(live-gateway): per-(stream,channel) dual-tee recording + manifest`
7. `feat(live-gateway): cross-stream time alignment (receive-time default, configurable)`
8. `feat(live-gateway): submit-for-processing manifest hand-off to async pipeline`
9. `test(e2e): multi-stream/multi-channel suite (6 scenarios)`
