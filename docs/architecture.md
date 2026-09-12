# Architecture

SAP is a multi-stage audio transcription pipeline coordinated entirely through Redis
Streams. Each stage is a standalone worker process consuming one stream and producing onto
the next, so the pipeline is horizontally scalable and crash-resilient without a central
orchestrator.

On top of that async pipeline sit four live-facing systems:

- **Live transcription** (Phases 12-19): streaming WebSocket ASR with per-turn model
  routing, per-track recording, and rolling correction.
- **TTS streaming** (Phase 20): tiered text-to-speech with language detection, a voice
  catalog, and conversation-attached delivery.
- **Voice agent** (Phase 21): a conversation layer that wraps a live session, adding a
  wake phrase, barge-in, end-of-thought, and dual client/admin delivery.
- **Transcription V2** (Phase 18): async-pipeline extensions for keyterms, prompts,
  find/replace, premade modes, filler filtering, name replacement, and multi-channel audio.

This document covers the whole system. Companion docs hold the detailed schemas and
protocols: [transcription-v2.md](transcription-v2.md), [live-architecture.md](live-architecture.md),
[tts.md](tts.md), [voice-agent.md](voice-agent.md), and [api.md](api.md).

---

## Async transcription pipeline

### Pipeline overview

```
                         ┌─────────────┐
   audio ──►  gateway ──► │ preprocess  │──┐
               (HTTP)      └─────────────┘  │
                                            ├──► q:diarize ────────────┐
                                            │                          ├─► q:align-merge (fan-in gate)
                                            └──► q:transcribe-primary ─┘
                                                                          │
    result ◄── finalize ◄── q:finalize ◄── speaker-label ◄── q:speaker-label ◄── escalate-reconcile
                 ▲                                                             ▲
                 └──────────── (enrollment side-loop: q:enrollment-update) ────┘
```

Seven stages, in order: `preprocess → diarize → transcribe-primary → align-merge →
escalate-reconcile → speaker-label → finalize`. The first stage fans **out** to two
parallel workers; a **fan-in gate** waits for both before the merge stage runs.

| Stage | Stream | Consumer group | What it does |
|---|---|---|---|
| gateway | - | - | Accepts upload, writes audio to shared volume, enqueues `q:preprocess` |
| preprocess | `q:preprocess` | `preprocess` | Decodes/validates audio, splits into segments, fans out |
| diarize | `q:diarize` | `diarize` | Speaker segmentation + embeddings |
| transcribe | `q:transcribe-primary` | `transcribe` | ASR on each segment |
| align-merge | `q:align-merge` | `align-merge` | Merges diarization + transcription into aligned segments |
| escalate-reconcile | `q:escalate-reconcile` | `escalate-reconcile` | Re-transcribes low-confidence segments, merges hypotheses |
| speaker-label | `q:speaker-label` | `speaker-label` | Labels speaker clusters (or passthrough) |
| finalize | `q:finalize` | `finalize` | Assembles result, delivers held connection + webhook |
| (side) enrollment | `q:enrollment-update` | `enrollment-update` | Self-updating speaker enrollment loop |
| (side) dead-letter | `q:dead-letter` | `dlq-monitor` | Failed jobs after N delivery attempts |

### Data flow

1. `gateway` receives a `multipart` POST (`audio` file + `request` JSON), generates a
   `JobId` (UUIDv4), writes the audio to `{shared_volume}/{job_id}/original.wav`, seeds the
   `job:{job_id}` Redis hash, and enqueues a `PreprocessMessage` on `q:preprocess`.
2. Each worker reads a message, processes it, updates the `job:{job_id}` hash, and enqueues
   the next stage's message. Audio/segment artifacts are passed by **path on the shared
   volume**, never through Redis.
3. `finalize` assembles the final `TranscriptResult`, publishes completion on Redis pub/sub
   (so a held gateway connection can return), and fires the webhook if `webhook_url` is set.

### Redis Streams design

- **Consumer groups** give at-least-once delivery with per-consumer PEL
  (pending entries list). Each worker runs its own group with a stable consumer name.
- **`XAUTOCLAIM` reaper**: a background loop in each worker reclaims PEL entries idle
  longer than `min_idle` (60s), which is how a killed worker's in-flight message gets
  redelivered to a surviving replica without re-running earlier stages.
- **Idempotency / exactly-once fan-in**: `FanInGate.check_and_enqueue` uses `HSETNX
  {stage}_done` on the job hash. The align-merge gate waits for both `diarize_done` and
  `transcribe_done`; only the *last* worker to finish sees `HSETNX` return 1 and enqueues
  `q:align-merge`. Redelivered messages are no-ops (the done flag already exists).
- **Delivery accounting**: each redelivery increments `job:{id}` field `delivery_count`.
  After `max_delivery_count` (default 3), the reaper `XACK`s the message and `XADD`s it to
  `q:dead-letter`, and marks the job `failed`.
- **`data` field convention**: every stream entry is `XADD <stream> MAXLEN ~ 10000 * data
  <json>`; the single `data` field holds the serde-JSON of the message struct.

### Escalation & reconciliation

`align-merge` produces aligned segments with per-segment confidence. The
`escalate-reconcile` worker compares each segment's agreement score against
`escalation_threshold` (default `0.05`):

- **`escalation_width=0`**: primary transcript only, no escalation.
- **`escalation_width=1`**: confidence-select; low-agreement segments are re-transcribed by
  the secondary model, and the higher-confidence hypothesis wins.
- **`escalation_width=2`**: ROVER; primary + secondary + tertiary hypotheses are
  word-aligned and merged by vote, producing a reconciled text plus per-hypothesis entries.

QA scoring runs on top of whichever reconciliation path executed: each segment gets an
`agreement_score`; segments below `qa_flag_threshold` (default `0.70`) are
`flagged_for_review: true` with all hypotheses retained.

Thresholds are per-request overrides (`escalation_threshold`, `qa_flag_threshold`) or
service config defaults. Reconciliation is deterministic/algorithmic (ROVER-style), never
LLM-based.

### Speaker labeling

Five routing paths, selected by the `speaker_source` field of the request:

| Path | Trigger | Behavior |
|---|---|---|
| passthrough | `speaker_source` absent, no `num_speakers` | Clusters stay `SPEAKER_00`-style, unlabeled |
| count-only | `speaker_source` absent, `num_speakers` set | Same, but `label`/`confidence` cleared |
| in-cluster | `type: "in_cluster"` | Match clusters against pgvector-enrolled speakers |
| external API | `type: "external_api"` | Fetch raw snippets over HTTP, embed, match |
| external Postgres | `type: "external_postgres"` | Fetch `bytea` snippets from an external DB |

All three full-labeling tiers share one path: compute per-cluster centroid embeddings from
segment audio, then **in-memory brute-force cosine** matching against candidate embeddings
(threshold `similarity_threshold`, default `0.7`).

- **pgvector schema**: `speaker_enrollments` (speaker_id, user_id, display_name) and
  `speaker_samples` (speaker_id FK, `embedding vector(192)`, audio_path, confidence). An
  `ivfflat vector_cosine_ops` index exists, but matching is currently done in Rust; the
  index is storage-only until an ANN operator query is added.
- **Enrollment self-update**: matched segments with `confidence >= enrollment_confidence_floor`
  (default `0.95`) are re-enrolled via `q:enrollment-update`, then `enforce_sample_cap`
  evicts the oldest/lowest-confidence samples above the cap (default 20).
- **Identifier sanitization**: external-Postgres table/column names are allowlisted against
  `^[A-Za-z_][A-Za-z0-9_]*$`; user-id values are SQL-bound (`ANY($1)`), never interpolated.

### Transcription V2

Phase 18 extended the request schema and the finalize worker. The full wire types live in
`crates/sap-core/src/types.rs` (`TranscriptionRequest`, `SpeakerCountRange`,
`KeytermEntry`, `FindReplaceEntry`, `KeytermMatch`, `ChannelSpeakers`); the post-processing
pipeline lives in `services/finalize-worker/src/`.

**Request fields**

- **`num_speakers`** is now a `SpeakerCountRange` `{ "min", "max" }`; `min: null` means no
  lower bound and `max: null` means auto-detect. The legacy V1 plain-integer form is
  deliberately rejected at deserialization (no alias, no untagged tolerance).
- **`keyterms`** bias recognition toward a domain. Each entry is a plain string
  (`"CBT"`) or an alternate-spelling group (`{ "keys": ["CBT", "see BT"] }`). For a group,
  the canonical output is the longest variant; every variant remains a matching input.
- **`prompt`** is scene-setting context fed to `asr-primary`. When a premade `mode` is also
  set, a user `prompt` fully replaces the mode prompt (never concatenated).
- **`find_replace`** applies literal, case-insensitive detect-and-rewrite directives. Each
  entry has `key`, `value`, `replace`, and optional `keys` alternates. When `replace` is
  `true` the matched span is rewritten to `value`; when `false` the match is only recorded
  for the per-segment `keyterms` annotation and the text is left untouched.
- **`mode`** selects a static bundle of prompt + keyterms + find/replace entries assembled
  in the finalize worker. Premade modes are `pharmaceutical` and `legal`
  (`PREMADE_MODES` in `sap-core`). Bundles are in-code static data
  (`services/finalize-worker/src/modes.rs`); unknown modes are rejected at the gateway and
  treated as "no mode" by finalize.
- **`filter_filler_words`** removes disfluencies ("um", "uh", ...) from the final text.
  Matching is case-insensitive and removes a filler only as a standalone word, never as a
  substring of a longer word. Lists are per-language (`services/finalize-worker/src/filler.rs`);
  an unlisted language uses an empty list, so it is never over-filtered.
- **`speaker_labels`** is a speaker-id → output-label override map, keyed by the enrolled
  speaker's `user_id`.
- **`replace_labels_in_transcript`** (default `true`) makes the in-cluster tier rewrite
  spoken candidate names to their resolved label inside the transcript text
  (`services/speaker-label-worker/src/name_replace.rs`). A candidate name owned by two
  differently-labeled speakers is dropped as ambiguous rather than rewritten arbitrarily.
- **`channel_speakers`** is a per-channel speaker config array; index equals channel
  number. A present value takes precedence over the top-level speaker knobs for that channel.

**Multi-channel diarization**

For genuinely multi-channel audio, `preprocess` deinterleaves the source into one mono WAV
per channel under `{job}/channels/ch_{i}.wav` and passes a `DiarizeChannel` list downstream
(`services/preprocess-worker/src/handler.rs`). The diarize worker then diarizes each channel
independently, namespacing speakers as `ch{i}_{original}` and tagging each stored turn with
its channel (`services/diarize-worker/src/handler.rs`). `align-merge` sorts turns
channel-then-start so overlapping turns from different channels assign deterministically,
and emits a `Segment.channel` field for multi-channel audio
(`services/align-merge-worker/src/merge.rs`). Mono audio with a `channel_speakers` list is
ignored.

**Finalize post-processing order**

`services/finalize-worker/src/postprocess.rs` runs one coherent pass per segment, and only
when there is work to do (a mode, keyterms, find/replace, or filler filtering). With no
mode and no V2 fields the pipeline is skipped and segments stay byte-identical. The order is:

1. **Keyterm detection** on the pre-rewrite text (annotate-only; `annotate.rs`).
2. **Find/replace** rewrites the text; its matches are recorded in pre-rewrite coordinates
   (`find_replace.rs`).
3. **Filler removal runs last** so keyterm and find/replace detection always see the
   original wording (`filler.rs`).
4. **Offset remap**: `assemble_matches` merges keyterm and find/replace matches and remaps
   every offset into the final published text, applying rewrite edits then filler deletions
   (`annotate.rs`). The result is written to `segment.keyterms`, or `None` when empty
   (V1-safe output shape).

### Gateway delivery

Two delivery paths for the final result:

- **Held connection**: if `max_http_wait_seconds > 0`, the gateway subscribes to a Redis
  pub/sub channel and holds the HTTP connection until the result is published (or the
  timeout elapses), then returns the full `TranscriptResult` with `200`. Timeout → `202`
  with `{job_id, status: "pending"}`.
- **Webhook**: `finalize` POSTs the result to `webhook_url` (best-effort; see
  [docs/api.md](api.md) for the payload).

---

## Live transcription system

The live system streams audio over WebSocket, transcribes it turn-by-turn in near real
time, records every track to the shared volume, and can hand the recording off to the async
pipeline for offline-quality processing. Core code: `services/live-gateway/src/`,
`crates/sap-live-core/src/`, and `services/live-correction-worker/src/`.

### Sessions and WebSocket framing

A client creates a session with `POST /v1/live-sessions`, which mints an access + refresh
token pair and stores a `SessionRecord` in Redis. The client then opens
`GET /v1/live-sessions/{session_id}/stream?access_token=...`, which is authorized before
upgrade (`services/live-gateway/src/ws.rs`). On accept the server assigns a per-session
monotonic `stream_id` and sends it back in a `stream_ack` event. A session may hold several
concurrent WebSocket connections, each with its own `stream_id`.

Audio arrives as binary frames parsed from a length-prefixed wire format
(`crates/sap-live-core/src/chunk.rs`):

```text
[sequence_index: u32 BE][payload_length: u32 BE][flags: u8][channel_index: u8?][payload...]
```

Flag bits are `FLAG_AUDIO_CHUNK` (0x01), `FLAG_END_OF_STREAM` (0x02), and
`FLAG_HAS_CHANNEL` (0x04). When `FLAG_HAS_CHANNEL` is set a `channel_index: u8` byte
follows the flags; V1 frames without it parse as channel 0. Partial frames are buffered and
drained when complete.

### The `(stream_id, channel_index)` track model

All ordering, recording, and transcript events are keyed by the triple
`(session_id, stream_id, channel_index)`. The `ChunkHandler`
(`services/live-gateway/src/chunk_handler.rs`) reorders out-of-order chunks per track using
a per-track `pending` map and watermark, dedupes, appends to the recorder, feeds the turn
pipeline, and acks each contiguous watermark advance back to the owning connection.

The **dual-tee** is the fork inside chunk handling: every ordered audio chunk goes two
places at once:

1. The `SessionRecorder`, which appends raw 16 kHz mono 16-bit PCM to
   `live/{session}/{stream}/{channel}.raw` (`services/live-gateway/src/recorder.rs`).
2. The `TurnPipeline`, which drives VAD, language identification, and model routing
   (`services/live-gateway/src/turn_pipeline.rs`).

When the last connection of a session closes, the handler finalizes all tracks and writes a
`manifest.json` recording manifest. Each channel entry carries `file` (a shared-volume
relative path) and `start_offset_seconds`.

### Cross-stream time alignment

`SessionTimeline` (`services/live-gateway/src/timeline.rs`) records each track's first-seen
instant and derives `start_offset_seconds` relative to the earliest-arriving track (the
session epoch). This is receive-time anchoring, the default `live.time_alignment` strategy;
a `ClientTimestamp` variant is a config seam for a future framing amendment. Offsets order
tracks deterministically (first-seen, then stream id, then channel) so the manifest and the
combined WAV agree.

### Turn pipeline and model routing

Per track, the `TurnPipeline` runs VAD turn detection, drains an LID buffer at turn start,
runs language identification, then routes the turn to an ASR model over WebSocket. Model
routing (`services/live-gateway/src/model_router.rs`) is two-tier:

- **Fast tier**: a `language → WebSocket URL` map (`live.fast_languages`, e.g. `en` →
  `asr-live-fast-en`). A turn routes to the fast model only when LID confidence meets
  `min_lid_confidence` (default 0.5) and a mapping exists.
- **Fallback**: everything else, plus any fast-model connect failure, routes to the broad
  multilingual fallback (`asr-live-fallback`).

A missing LID model (sherpa disabled or paths unset) degrades gracefully: every turn routes
to the fallback. Transcript events (`turn_start`, `partial_text`, `final_text`, `turn_end`)
are re-tagged with the originating `stream_id` and `channel` and broadcast to all of the
session's connections.

### Rolling correction

When a session enables `rolling_correction`, the `live-correction-worker`
(`services/live-correction-worker/src/`) subscribes to `session:*:turns` (published by the
gateway at each turn end). It accumulates a trigger per track and, when the configured
threshold fires (`window_lifetime` seconds or `turn_count`), extracts the trailing audio
window from the `.raw` recording, re-decodes it with `asr-primary` (vLLM), diffs the
fast-tier text against the accurate text, and publishes character-offset correction spans
to `session:{id}:corrections`. The gateway's `CorrectionRelay` PSUBSCRIBEs to
`session:*:corrections` and forwards each correction to the client as a `correction` event.
Correction windows are per-track and locked with a short `SET NX EX` so only one worker
processes a given window.

### Submit-for-processing handoff

A live session can be submitted to the async pipeline for offline-quality results via
`POST /v1/live-sessions/{id}/submit-for-processing`
(`services/live-gateway/src/handoff.rs`). The handoff:

1. Reads the `manifest.json`, combines per-track raw PCM into one N-channel WAV aligned by
   each track's `start_offset_seconds` (shorter tracks zero-padded), or converts a legacy
   single-track `recording.raw` to mono WAV.
2. Builds a `TranscriptionRequest` from the submit payload (the live mirror is V1-shaped;
   V2 knobs are left at their defaults), writes the job record with `source: live_session`,
   and enqueues `q:preprocess`.

Submit-on-an-open-session pre-allocates a `job_id` and fires at close; submit-on-a-closed
session enqueues immediately. The outcome distinguishes `queued_immediate`,
`queued_at_close`, `already_submitted`, and error cases (expired, not found, recording
missing).

---

## TTS streaming

Phase 20 adds text-to-speech behind `tts-gateway` (`services/tts-gateway/src/`), fronting
two upstream model services: `tts-primary` (Qwen3-TTS) and `tts-fallback` (Chatterbox).
Both upstreams expose an OpenAI-compatible `/v1/audio/speech` endpoint and reject voice
cloning at the HTTP boundary.

### Language detection and override

`services/tts-gateway/src/lid.rs` detects language from the input text without any external
crates or network: non-Latin text is classified by Unicode script, and Latin text is scored
against compact per-language stopword sets. An explicit `language` field in the request
skips detection entirely (its value is normalized). Finetune tags such as `pt-br`,
`zh-cmn`, `es-mx-latam`, `es-es`, and `pt-pt` are preserved in full.

### Tiered routing

`services/tts-gateway/src/route.rs` selects a model tier:

- **Primary** (Qwen3-TTS CustomVoice): `en, zh, ja, ko, de, fr, ru, pt, es, it`.
- **Fallback** (Chatterbox): 23 languages, including dedicated single-language finetunes.

Primary wins on overlap. A language supported by neither tier produces a **hard 400**
("language not supported by either configured model").

### Voice catalog

The gateway serves stable voice ids resolved per tier from a TOML catalog
(`services/tts-gateway/src/voices.rs`, default `voices.toml`). Each entry maps one id to a
`primary` and a `fallback` preset name. When the catalog file is absent the gateway falls
back to a placeholder of three agent voices (`agent-default`, `agent-warm`, `agent-calm`).
An unknown voice id is a 400.

### Delivery: standalone vs conversation-attached

- **Standalone** (no `conversation_id`): the gateway returns `202 Accepted` with an
  `x-tts-request-id` header and streams the synthesized `audio/wav` bytes as the chunked
  response body.
- **Conversation-attached** (a `conversation_id` is present): the gateway spawns a delivery
  task that publishes raw audio bytes to the Redis pub/sub channel
  `conversation:{id}:agent_audio` and returns `202` with `{ tts_request_id }`. Phase 21's
  voice agent subscribes to this channel and forwards each message to the conversation's
  client stream as a binary frame.

### Cancellation

An in-flight synthesis can be cancelled with `POST /v1/tts/stream/{id}/cancel`. The gateway
keeps a `CancellationRegistry` (`services/tts-gateway/src/cancel.rs`) mapping each
`tts_request_id` to a watch channel; cancelling flips the watch, and the streaming body
stops promptly and removes its registry entry.

---

## Voice agent

Phase 21 adds `voice-agent-gateway` (`services/voice-agent-gateway/src/`), a conversation
layer that wraps a live session. On `POST /v1/conversations` it creates a live session via
`live-gateway`, then runs a bridge (`services/voice-agent-gateway/src/bridge.rs`) that acts
as an extra WebSocket client of the live gateway and, simultaneously, a Redis pub/sub
subscriber on `conversation:{id}:agent_audio` (the TTS channel). Live transcript events flow
through the bridge to the client; agent audio flows from Redis to the client as binary
frames.

### Conversation state machine

`services/voice-agent-gateway/src/state.rs` defines three states:

```
listening_for_wake ──► conversation_active ──► stopped (terminal)
         └───────────────────────────────► stopped
```

Allowed transitions are `listening_for_wake → conversation_active`,
`listening_for_wake → stopped`, and `conversation_active → stopped`. `stopped` is terminal.
A conversation with no wake phrases starts directly in `conversation_active`. Records are
persisted to Redis as a single-field hash `conversation:{id}`.

### Wake-phrase fuzzy matching

`services/voice-agent-gateway/src/wake.rs` matches fast-tier ASR spans against configured
wake phrases using a tolerance-bounded edit-distance search rather than a keyword-spotting
model: no training, no fixed vocabulary. Text and phrases are normalized, exact
containment is a fast path, otherwise the minimum Levenshtein distance over substring
windows within `ceil(tolerance * phrase_len)` characters is checked. A match emits
`wake_detected` and transitions the conversation to `conversation_active`.

### Barge-in

`services/voice-agent-gateway/src/barge_in.rs` runs a VAD over inbound audio. A speech
onset while agent audio is playing emits a `barge_in` event and, when
`barge_in_auto_cancel` is set, cancels the in-flight TTS stream by calling the TTS
gateway's cancel endpoint.

### End-of-thought

`services/voice-agent-gateway/src/end_of_thought.rs` tracks elapsed silence after a turn
end. Once `end_of_thought_silence_threshold_seconds` (default 8.0) elapses with no new
turn, the tracker fires once per silence period. In `signal_only` mode it emits
`end_of_thought`; in `auto_stop` mode it transitions the conversation to `stopped`.

### Dual delivery

`services/voice-agent-gateway/src/dual.rs` and `events.rs` implement a two-stream hub per
conversation:

- **Client stream** (`/v1/conversations/{id}/client-stream`): transcript JSON events plus
  binary agent-audio frames. `wake_detected` and `stopped` events also reach clients.
- **Admin stream** (`/v1/conversations/{id}/admin-stream`): the same transcript events as
  JSON plus conversation events (`wake_detected`, `barge_in`, `end_of_thought`, `stopped`)
  and commands flowing the other way (`stop_conversation`, `cancel_agent_audio`,
  `agent_audio_started`, `agent_audio_ended`).

`POST /v1/conversations/{id}/stop` (or a `stop_conversation` admin command) drives the
bridge to `stopped`.

---

## System relationship

The live gateway is the common substrate: the voice agent wraps it as a WebSocket client,
and TTS feeds agent audio back into the voice agent through Redis pub/sub.

```
                        ┌──────────────────────────────────────────────┐
                        │                 Redis pub/sub                 │
                        │  session:*:turns  session:*:corrections       │
                        │  conversation:{id}:agent_audio                │
                        └──────────────────────────────────────────────┘
                             ▲            ▲                 │
                             │            │                 ▼
  client ──WS──► live-gateway │   live-correction-worker    │
                             │            │                 │
                             │            │                 │
  voice-agent-gateway ──► (acts as a WS client of live-gateway) ──► forwards agent audio to client stream
        │                                                       ▲
        │ POST /v1/conversations → live-gateway                 │
        └───► tts-gateway ──► tts-primary / tts-fallback ───────┘
```

- `live-gateway` ingests chunks, runs the turn pipeline, records tracks, and relays
  corrections.
- `voice-agent-gateway` wraps a live session, listens for the wake phrase, and coordinates
  barge-in and end-of-thought over the live event stream.
- `tts-gateway` synthesizes agent speech and publishes it to
  `conversation:{id}:agent_audio`, which the voice agent forwards to the client.

---

## Component map

| Service | Type | Port | Role |
|---|---|---|---|
| gateway | HTTP (axum) | 3000 | Async entry point; held connection + webhook |
| preprocess-worker | Redis consumer | 9101 (health) | Audio decode, VAD segmentation, multi-channel split, fan-out |
| diarize-worker | Redis consumer | 9102 (health) | Per-channel diarization via `diarization` model service |
| transcribe-worker | Redis consumer | 9103 (health) | Primary ASR via `asr-primary` |
| align-merge-worker | Redis consumer | 9104 (health) | Fan-in gate + diarization/transcript alignment |
| escalate-reconcile-worker | Redis consumer | 9105 (health) | Re-transcription + ROVER reconciliation + QA scoring |
| speaker-label-worker | Redis consumer | 9106 (health) | Cluster labeling, enrollment side-loop, name replacement |
| finalize-worker | Redis consumer | 9107 (health) | Result assembly, V2 post-processing, pub/sub + webhook |
| dlq-worker | Redis consumer | 8090 | Drains the dead-letter queue |
| asr-primary | model service | 8000 (GPU) | Qwen3-ASR via vLLM |
| asr-secondary | model service | 8001 | Whisper large v3 (sherpa-onnx) |
| asr-tertiary | model service | 8002 | Parakeet-TDT (sherpa-onnx) |
| diarization | model service | 8003 | pyannote segmentation + 3D-Speaker embeddings |
| asr-live-fallback | model service | 8004 | Multilingual streaming ASR (sherpa-onnx Paraformer), WebSocket `/stream` |
| asr-live-fast-en | model service | 8005 | English Zipformer streaming ASR, WebSocket `/stream` |
| tts-primary | model service | 8010 (GPU) | Qwen3-TTS via vLLM-Omni, CustomVoice presets only |
| tts-fallback | model service | 8011 | Chatterbox-Multilingual streaming TTS, preset voices only |
| tts-gateway | HTTP (axum) | 3120 | TTS language detection, tiered routing, voice catalog, cancellation |
| live-gateway | HTTP + WebSocket (axum) | 8090 | Live sessions, chunk ingestion, turn pipeline, recording, handoff |
| voice-agent-gateway | HTTP + WebSocket (axum) | 8091 | Conversations: wake phrase, barge-in, end-of-thought, dual delivery |
| fallback-ingest | HTTP (axum) | 3200 | Authenticated HTTP chunk ingestion fallback for live audio |
| live-correction-worker | Redis pub/sub consumer | - (no HTTP port) | Rolling correction: re-decodes windows, diffs, publishes spans |
| admin | Next.js | 3001 | Dashboard (reads Postgres) |

---

## Companion docs

- [transcription-v2.md](transcription-v2.md): V2 request schema, merge semantics, name
  replacement, multi-channel, filler filtering.
- [live-architecture.md](live-architecture.md): live session lifecycle and WebSocket
  protocol in depth.
- [tts.md](tts.md): TTS API, tier routing, voice catalog, cancellation.
- [voice-agent.md](voice-agent.md): conversation state machine, event + command schema.
- [api.md](api.md): full HTTP API reference for async, live, TTS, and conversation
  endpoints.

## Related specifications

- [prds/transcription-pipeline-v2.md](../prds/transcription-pipeline-v2.md): async transcription V2 PRD.
- [prds/live-transcription-v2.md](../prds/live-transcription-v2.md): live transcription V2 PRD.
- [prds/tts-streaming-prd.md](../prds/tts-streaming-prd.md): streaming TTS PRD.
- [prds/voice-agent-prd.md](../prds/voice-agent-prd.md): voice agent PRD.
- [plans/22-docs-update.md](../plans/22-docs-update.md): docs update implementation plan.
