# Live (streaming) transcription — build spec for Claude Code

This is a **separate system** from the async pipeline in `transcription-pipeline-prd.md` —
treat that document as already-in-progress and don't re-derive or duplicate it here. This
system shares infrastructure with it (Redis, the shared volume, Postgres where relevant) and
hands off to it explicitly (§5), but has its own services, its own transport, and
deliberately different tradeoffs: **speed over accuracy**. As with the other document, every
"Requirement" is something to build, every "Assumption" is something to flag back if wrong,
and every "Open question" needs an answer before you commit to an irreversible choice.

## 1. Goals

- Speech-to-text latency on the user side of **under 1 second** under good network
  conditions (sub-50ms client round trip), with a hard ceiling of **under 5 seconds**
  regardless of conditions.
- Words stream to the client as soon as the model emits them — not buffered per-turn, not
  buffered per-file.
- Lower accuracy than the async pipeline is explicitly acceptable in exchange for latency.
- Multilingual support via a two-tier model strategy: a small, admin-configured set of
  languages get dedicated, always-warm, low-latency single-language models; any language
  outside that set falls back to a slower (but still streaming) broad-coverage model (§4.2).
- Every live session's audio is simultaneously (a) fed to the live ASR path and (b) recorded
  to durable storage, so it can optionally be run through the accurate async pipeline later.
- The async accuracy pipeline is **never triggered automatically** by a session existing or
  ending on its own — only by an explicit API call (§5). That call can be made while the
  session is still open, in which case the job is queued to fire the moment the session
  closes, rather than running against a partially-recorded file.
- Session identity is a first-class resource, decoupled from any one WebSocket connection —
  a session can be composed of multiple concurrent WebSocket streams, each potentially
  multi-channel, diarized jointly once submitted to the async pipeline (§4.4).
- Unclaimed session recordings (never submitted to the async pipeline) expire automatically
  after a configurable duration.
- Optionally, a session can request a rolling correction pass — periodically re-transcribing
  recently-completed audio at higher accuracy and streaming corrections for the fast-tier
  text already sent, without waiting for the full `submit-for-processing` pipeline (§12).
- Every endpoint a client talks to directly (the WebSocket stream, `submit-for-processing`,
  and the client SDK's fallback ingest path) is authenticated with a short-lived, minted
  access token plus a longer-lived refresh token, minted at session creation (§15).
- This system is the foundation two other systems build on: `voice-agent-prd.md` (wake
  phrases, barge-in, turn-taking/end-of-thought prediction, and an admin-hook websocket for
  external agent logic) and `tts-streaming-prd.md` (synthesized agent audio delivered back to
  the client). Neither is this document's concern to build, but this system's session model,
  turn detection, and event schema need to stay stable enough for both to build on without
  requiring rework here.

## 2. Non-goals

- No diarization, escalation/ROVER, QA flagging, or speaker labeling in the live path itself
  — those stay exclusively in the async pipeline. The live path's only job is fast raw text.
- No custom idle/abandoned-session timeout logic beyond standard WebSocket connection
  handling — see Assumptions.
- No translation, no LLM post-processing — same as the async pipeline's non-goals.

## 3. Relationship to the async pipeline

This system reuses, rather than reimplements, the async pipeline's infrastructure and
ingestion contract:

- **Redis** — same instance/cluster, used here for live session state (§4.3) in addition to
  whatever it already backs for the async system.
- **Shared volume** — same volume, used here to durably record live-session audio. The async
  pipeline's `q:preprocess` stage already expects a file path on this volume, which is
  exactly what a recorded live session produces — so submitting a live session for accurate
  processing (§5) is a thin wrapper around the async pipeline's existing `gateway` ingestion,
  not new pipeline logic.
- The async pipeline's full request schema (`escalation_width`, `keyterms`, `speaker_source`,
  `num_speakers`, `webhook_url`, etc. from that document's §7) is reused as-is for the
  job-config payload on `submit-for-processing` (§7 below) — don't invent a parallel schema.
- **`client-audio-sdk-prd.md`** — the browser client this system's WebSocket API serves. It
  depends on two things this system must provide: the authentication contract in §15, and a
  guarantee that this system's audio ingestion is tolerant of out-of-order chunk delivery
  (§4.5) — the client SDK's dual-path/reconnect design means chunks are not guaranteed to
  arrive in the order they were captured, and this system's recording logic has to account
  for that rather than assuming arrival order is capture order. In the other direction, §4.4's
  multi-channel-within-one-stream support requires that document's chunk framing (§4.2 there)
  to add a channel index — flagged there as a required amendment, not assumed already done.

## 4. Architecture

### 4.1 Session and connection model

A session is created explicitly, independent of any WebSocket:

```
POST /v1/live-sessions  ->  { "session_id": "..." }
```

The client then opens a WebSocket referencing that id to begin streaming audio and receiving
live transcript events:

```
wss://.../v1/live-sessions/{session_id}/stream
```

Keeping session creation and stream attachment as two separate steps is deliberate — it's
what makes §4.4 (multiple WebSockets per session, later) a config/logic change rather than a
data-model rework.

### 4.2 Language routing: fast-tier vs. fallback

Owned by `live-gateway`. Per **turn** (not per session — see §4.3 for why), not per file:

1. When a new turn starts (first speech after a silence gap — see §4.3), buffer a short
   window of audio (on the order of a second) and run it through a fast language-ID pass.
2. If the detected language is in the admin-configured fast-tier set, stream the rest of
   that turn's audio to the corresponding dedicated model, e.g. `asr-live-fast-en`,
   `asr-live-fast-zh` — one small, low-latency streaming transducer/CTC model per configured
   language (sherpa-onnx streaming zipformer, Parakeet-TDT, or FunASR streaming Paraformer
   are reasonable per-language choices depending on the language).
3. If the detected language is **not** in the fast-tier set, stream to `asr-live-fallback` —
   one broader multilingual streaming-capable model (e.g. Fun-ASR-MLT-Nano) that trades some
   latency for language breadth.
4. Both tiers expose the same interface to `live-gateway` (chunk-in, partial-token-out) so
   the routing logic doesn't need to special-case which tier it's talking to.

The fast-tier language set is deployment-level config (§8), not per-request — admins decide
which languages get dedicated always-warm model containers based on their actual traffic.

### 4.3 Turn detection's role here

Turn boundaries matter for more than deciding when to stop showing partial text — a turn
**start** is also the trigger for the language-routing decision in §4.2, since routing has to
happen before most of the turn's audio has arrived in order to keep latency low, not after.

- VAD (`earshot`) plus a tunable silence-duration threshold marks turn start/end, per the
  turn-detection design already discussed for this system generally.
- **Turn start** → buffer briefly, run LID, pick the model per §4.2, then stream the
  remainder of the turn to that model with partial results flowing to the client immediately
  as they're produced.
- **Turn end** → close out that turn's streaming decode context, finalize whatever text was
  produced, and reset for the next turn's fresh LID/routing decision.

This means different turns within the same session can legitimately be routed to different
backend models if the speaker or language changes turn-to-turn — the architecture doesn't
assume one model per session.

### 4.4 Multiple WebSockets per session (multi-stream, multi-channel)

A session can have multiple concurrent WebSocket streams attached, and each stream can itself
carry multiple audio channels (e.g. one stereo connection). This composes with
`transcription-pipeline-prd.md` §13.3's multi-channel diarization: the accurate async pass
already diarizes channels independently, so this system's job is producing a recording that
preserves stream and channel identity correctly, not doing anything diarization-specific
itself.

- **Attaching a stream**: a WebSocket connects to
  `wss://.../v1/live-sessions/{session_id}/stream` same as before; the server assigns a
  `stream_id` (returned in a connection-ack message) rather than the client choosing one, to
  avoid collision handling. A session's first stream and its fifth stream are structurally
  identical — there's no special-cased "primary" stream.
- **Channels within a stream**: a stream carrying more than one channel needs each audio
  chunk tagged with a channel index so the server can demultiplex it. This requires an
  addition to `client-audio-sdk-prd.md` §4.2's chunk framing (a channel index alongside the
  existing `sequence_index`) — flagged as a required amendment to that document, not
  redefined here, since chunk framing is that document's contract to own.
- **Turn detection, language routing, and live ASR** (§4.2, §4.3) all operate per
  `(stream_id, channel_index)` pair, independently — a turn on one channel doesn't gate or
  wait on any other channel or stream. This is a direct extension of the existing per-turn
  design, just with a finer-grained unit than "the session's one audio timeline."
- **Recording**: the dual-tee (§4.5) writes one file per `(stream_id, channel_index)` pair on
  the shared volume, plus a small manifest file mapping that structure and each track's start
  timestamp relative to session start. The async pipeline consumes this manifest (rather than
  assuming a single audio file) when `submit-for-processing` (§5) hands off — this is an
  extension to that hand-off, not a change to the async pipeline's own multi-channel
  diarization logic, which already expects a channel-indexed layout per its §13.3.
- **Client-facing events** (`turn_start`, `partial`, `final`, `turn_end`, `correction`, `ack`
  — §7) each get `stream_id` and `channel` fields so a client attached to a multi-stream
  session can attribute every event correctly.

**Cross-stream time alignment is the genuinely hard part of this**, and is called out
explicitly in Open Questions rather than assumed away: two WebSocket connections don't
necessarily start at the same wall-clock instant, and network jitter differs per connection,
so "start of stream A" and "start of stream B" need an explicit synchronization mechanism if
the async pipeline's multi-channel diarization is going to correctly align them into one
coherent timeline rather than two independently-correct-but-offset ones.

### 4.5 Dual-tee

Per audio chunk arriving on a session's WebSocket, `live-gateway` does two things
concurrently:

1. Forwards it (via the turn-routing logic in §4.2/§4.3) to whichever streaming ASR backend
   is active for the current turn, and relays emitted partial/final text back over the same
   WebSocket as soon as it's produced.
2. Appends it to that session's recording file on the shared volume, keyed by `session_id`.

Neither path blocks the other, and (2) has no dependency on how (1) is going — recording
continues even if, say, the fallback model is under load and running slower than usual.

**Chunks are not guaranteed to arrive in capture order.** The client SDK's reconnect and
dual-path fallback behavior (`client-audio-sdk-prd.md` §3–§4.3) means a chunk that arrived
late after a reconnect, or arrived via the SDK's separate fallback ingest endpoint instead of
this WebSocket, has no inherent ordering relationship to whatever arrived here in the
meantime. Every chunk carries a `sequence_index` per that document's §4.2 framing — recording
(2) must reorder by that index before treating the accumulated bytes as valid container data,
not assume arrival order is capture order. This matters most for Opus specifically, where an
out-of-order append can corrupt the container structurally rather than just reordering
content (see that document's §3 for why).

## 5. Session lifecycle and `submit-for-processing`

Session states: `open` (at least one WebSocket attached and streaming) → `closed` (all
WebSockets disconnected) → optionally `submitted`/`processing` (handed to the async
pipeline) → eventually `expired` if never submitted (§6). One additional state,
`awaiting_close_and_process`, covers the "queue the end" behavior:

```
POST /v1/live-sessions/{session_id}/submit-for-processing
  json fields: same job-config schema as the async pipeline's POST /v1/transcriptions,
               minus the audio itself (webhook_url, escalation_width, escalation_threshold,
               qa_flag_threshold, keyterms, speaker_source, num_speakers, ...)

Response 202:
  { "job_id": "...", "status": "queued_immediate" | "queued_at_close" }
```

Behavior:
- **Session already `closed`** when this is called → enqueue the async job immediately
  against the recorded file, same as a normal upload to the async pipeline's `gateway`.
  Respond with `status: "queued_immediate"`.
- **Session still `open`** when this is called → don't enqueue yet (the recording is still
  being appended to). Store the submitted job-config against the session, transition it to
  `awaiting_close_and_process`, and respond immediately with `status: "queued_at_close"` and
  a **pre-allocated** `job_id` so the caller has one stable id to poll or attach a webhook
  expectation to regardless of timing.
- **When the last WebSocket for a session closes**, `live-gateway` checks whether the session
  is in `awaiting_close_and_process`; if so, it automatically enqueues the async job at that
  moment using the stored config, using the pre-allocated `job_id`.
- **Calling `submit-for-processing` a second time** on a session that already has a job
  (either state) should be treated as idempotent — return the existing `job_id`/status rather
  than creating a duplicate job.

This call itself never holds the connection open the way the async pipeline's
`POST /v1/transcriptions` does — it always responds quickly with a `job_id`. Once the job
actually starts (immediately or at close), retrieve results the same way you would for any
async job: the async pipeline's `GET /v1/transcriptions/{job_id}` polling endpoint, or a
`webhook_url` included in the job-config payload. Don't build a second delivery mechanism
here.

## 6. Retention for unclaimed sessions

A session that reaches `closed` **without ever having `submit-for-processing` called against
it** (in either the immediate or queued-at-close sense) is "unclaimed." Its recording and
session state should be deleted after a configurable TTL.

- Config: `live.unclaimed_session_ttl_seconds`, admin-set, **validated to fall between 3600
  (1 hour) and 86400 (24 hours)** at config-load time — reject or clamp values outside that
  range rather than silently accepting them.
- A periodic cleanup pass (a scheduled task within `live-gateway`, or a small separate
  `session-reaper` service — your call) sweeps `closed` sessions past their TTL and removes
  both the recording file and the session's Redis state.
- Sessions in `awaiting_close_and_process` are never subject to this — they're claimed by
  definition, and they convert to a real async job the moment they close.

## 7. Full API surface

```
POST /v1/live-sessions
  json fields (all optional):
    rolling_correction: {
      "enabled": bool,                       # default false
      "mode": "window_lifetime" | "turn_count",  # required if enabled=true, mutually exclusive
      "window_lifetime_seconds": int | null,      # mode=window_lifetime only; default 30; range [15, 900]
      "turn_count": int | null                    # mode=turn_count only; no default, must be set; integer; range [5, 50]
    } | null
  -> { "session_id": "...", "access_token": "...", "access_token_expires_at": "...",
       "refresh_token": "...", "refresh_token_expires_at": "..." }        # see §15

wss://.../v1/live-sessions/{session_id}/stream?access_token=...          # see §15 re: query param
  client -> server: binary audio chunks, each framed per client-audio-sdk-prd.md §4.2
                    (sequence_index + payload_length + flags + payload — see §4.5)
  client -> server: { "type": "auth_refresh", "access_token": "..." }     # see §15
  server -> client: JSON events, e.g.
    { "type": "turn_start", "language": "..." }
    { "type": "partial", "text": "...", "ts": ... }
    { "type": "final", "text": "...", "ts": ... }        # see Open Questions re: revision
    { "type": "turn_end" }
    { "type": "correction", "spans": [ { "from_word_ts": ..., "to_word_ts": ..., "text": "..." } ] }
                                                          # only if rolling_correction.enabled — see §12
    { "type": "ack", "watermark": ... }                  # highest contiguous sequence_index
                                                          # durably received — see §4.5 and
                                                          # client-audio-sdk-prd.md §4.3/§7

POST /v1/live-sessions/{session_id}/submit-for-processing
  headers: Authorization: Bearer <access_token>          # see §15
  json: { webhook_url, escalation_width, escalation_threshold, qa_flag_threshold,
          keyterms, speaker_source, num_speakers, ... }   # same shape as the async pipeline
  -> 202 { "job_id": "...", "status": "queued_immediate" | "queued_at_close" }

POST /v1/auth/refresh
  json: { "refresh_token": "..." }
  -> 200 { "access_token": "...", "access_token_expires_at": "..." }
  -> 401 if the refresh token is invalid or expired
```

Final job results are retrieved exclusively through the async pipeline's existing
`GET /v1/transcriptions/{job_id}` and/or webhook mechanism — not through this API.

## 8. Deployment / config

- New services on top of the async pipeline's stack: `live-gateway`, one
  `asr-live-fast-<lang>` container per admin-configured fast-tier language, and
  `asr-live-fallback`. Same Swarm-stack-file approach as the async pipeline — add these as
  additional services in the same (or a composed) `docker-stack.yml`.
- Config file (mounted, not baked into the image) drives:
  - `live.fast_languages` — which languages have dedicated containers, and how
    `live-gateway` reaches each one.
  - `live.fallback_model_address` — where `asr-live-fallback` lives.
  - `live.turn_silence_threshold_ms` — turn-end heuristic, tunable.
  - `live.unclaimed_session_ttl_seconds` — bounded per §6.
- GPU scheduling for the model containers follows the same Swarm `generic_resources`
  approach as the async pipeline's model services.
- No new Postgres schema is needed for this system as currently scoped — session state lives
  in Redis; durable results live wherever the async pipeline already puts them once a job
  runs.

## 9. Suggested build order

1. `live-gateway` session lifecycle only: `POST /v1/live-sessions`, WebSocket attach/detach,
   session state transitions in Redis (`open` → `closed`) — no audio processing yet, just
   prove the connection/session model works, including a session surviving reconnects if
   that matters to you (flagged in Open Questions).
2. Dual-tee: wire the WebSocket's incoming audio to the shared-volume recording path only —
   verify a complete, correct audio file lands on the volume before adding any ASR.
3. Add one `asr-live-fast-<lang>` model and the turn-detection-driven routing to it for that
   single language, with partial/final events flowing back over the WebSocket. Get the
   latency budget validated end-to-end here before adding more languages.
4. Add `asr-live-fallback` and the LID-based fast-vs-fallback routing decision from §4.2.
5. Add remaining fast-tier languages per whatever the admin config specifies.
6. Build `submit-for-processing` and the `awaiting_close_and_process` state machine from §5,
   including the auto-fire-on-close behavior and job_id pre-allocation.
7. Build the retention/expiry sweep from §6.
8. Containerize and add to the shared Swarm stack file.

## 10. Assumptions (flag back if wrong, don't silently override)

- Idle/abandoned open sessions (a WebSocket that connects but the caller never properly
  closes) are handled by ordinary WebSocket-level connection timeouts, not custom
  application logic — no session-level idle timeout is being built here.
- LID and turn routing happen once per turn, not once per session — a session can legitimately
  span multiple languages/speakers across different turns, each routed independently.
- The job-config schema for `submit-for-processing` is identical to the async pipeline's
  `POST /v1/transcriptions` schema (minus the audio) — no separate live-specific config
  surface for job accuracy settings.
- Access tokens default to a 2-hour lifetime and refresh tokens to 24 hours (§15.1) — both
  proposed defaults, not confirmed numbers; the refresh token figure specifically depends on
  realistic maximum session length, which isn't otherwise bounded anywhere in this system.
- Refresh tokens are non-rotating for the MVP (§15.1) — the same refresh token is reused
  across multiple access-token refreshes rather than being replaced each time.

## 11. Open questions for me (ask before deciding)

- **Partial-result revision**: should emitted words ever be corrected after being sent (true
  partial → final revision, matching how most streaming ASR UIs work), or should every
  emitted token be treated as final the instant it's sent, given the explicit
  accuracy-for-speed tradeoff? This changes both the WebSocket event schema and the client
  contract, so it needs a decision rather than a default.
- Should a session support reconnection (same `session_id`, a new WebSocket attaching after
  an unexpected disconnect, resuming the same recording) before multi-WebSocket support
  (§4.4) exists, or is a dropped connection simply the end of that session for now?
- Confirm the default per-language model choices proposed in §4.2 (sherpa-onnx streaming
  zipformer / Parakeet-TDT / FunASR streaming Paraformer, depending on language) once you
  know which languages actually go in the fast tier — the right model differs by language
  and isn't a single fixed choice.
- Confirm the proposed 24-hour refresh token lifetime (§15.1) — it was picked without a
  concrete basis, since this system doesn't otherwise define a maximum expected session
  length to anchor it to.
- **Cross-stream time alignment for multi-stream sessions (§4.4)**: what synchronization
  mechanism establishes a shared timeline across independently-connecting WebSocket streams —
  client-supplied timestamps, a server-side handshake sequence, NTP-style clock sync, or
  something else? This needs an answer before multi-stream recordings can be reliably
  diarized as one coherent timeline rather than several offset ones.

## 12. Rolling correction pass (optional, per-session)

Off by default. When a session enables it, a higher-accuracy model periodically re-decodes
recently-completed audio and streams *corrections* for text the fast tier already sent,
without running the full `submit-for-processing` pipeline. This is a distinct mechanism from
the `submit-for-processing` accuracy pass (§5) — corrections are cheap and continuous;
`submit-for-processing` is the deliberate, complete, diarized/escalated/labeled pass.

### 12.1 Trigger modes — mutually exclusive, chosen per session

A session picks exactly one mode at creation time via `rolling_correction` (§7). Both modes
are turn-boundary-snapped: neither ever cuts a correction window mid-turn, since
re-transcribing a fragment out of context tends to produce a worse edge than accuracy gained
elsewhere.

- **`window_lifetime` (default mode, default 30s)** — accumulate completed turns since the
  last correction checkpoint. Once the cumulative duration of those turns is **greater than
  or equal to** `window_lifetime_seconds`, wait for the *current* turn to reach `turn_end`,
  then trigger a correction pass covering everything accumulated since the last checkpoint,
  and reset the checkpoint. Valid range: **15 seconds to 15 minutes (900s)** — reject or
  clamp values outside that range at session-creation time.
- **`turn_count`** — trigger a correction pass every N *completed* turns exactly, no time
  component. `turn_count` has **no default** — a session using this mode must supply it
  explicitly. Must be an integer; reject non-integer values. Valid range: **5 to 50**.
- Validation: reject a request that sets both `window_lifetime_seconds` and `turn_count`, or
  that sets `mode` without the field that mode requires, or that sets `turn_count` outside
  `[5, 50]` / `window_lifetime_seconds` outside `[15, 900]`.

### 12.2 Mechanism

Owned by a new service, `live-correction-worker`:

1. Track, per session (in Redis, alongside other session state), the running checkpoint —
   either elapsed duration since last correction or completed-turn count, matching whichever
   mode that session chose.
2. When the trigger condition fires, read the relevant window of the session's recording
   directly from the shared volume (the same dual-teed recording from §4.5 — no separate
   audio path needed) and send it to `asr-primary` (the same Qwen3-ASR/vLLM service the async
   pipeline already depends on) for a higher-accuracy re-transcription of that window.
3. Diff the re-transcription against the fast-tier text already streamed for that window.
   Reuse the same edit-distance alignment approach the async pipeline uses for ROVER (§5 of
   `transcription-pipeline-prd.md`), just comparing two hypotheses instead of voting across
   three — the output is a set of replace/insert/delete spans, not a full replacement blob.
4. Publish those spans to the session's Redis pub/sub channel; `live-gateway` relays them to
   the client as `correction` events (§7) over the same WebSocket the fast-tier text is
   already streaming on.

For the client to apply a correction rather than re-render everything, `partial`/`final`
events need a stable per-word reference (a timestamp or index) that a later `correction`
event's spans can point back to — carry that through from §7's event schema.

### 12.3 Notes

- This is independent of which live tier (`asr-live-fast-<lang>` or `asr-live-fallback`)
  produced the original text for a given turn — the correction pass always uses `asr-primary`
  regardless.
- This adds continuous background GPU load on `asr-primary` proportional to the number of
  concurrent sessions with rolling correction enabled, which is why it defaults to off and is
  opt-in per session rather than a global setting.

## 13. Additional assumptions from §12

- The `[15, 900]` and `[5, 50]` bounds are fixed validation limits, not themselves
  further admin-configurable — flag back if you'd rather these be deployment-level config
  too.
- Corrections only ever apply to already-completed turns (whatever the trigger mode
  accumulated) — never to the turn currently in progress.

## 14. Resolved design notes from §12

- **Very long single turns under `window_lifetime` mode**: confirmed acceptable to simply
  wait for `turn_end`, however long that takes, rather than forcing an early cut. A window's
  correction can run well past its configured `window_lifetime_seconds` if the turn in
  progress is unusually long — this is expected behavior, not a bug to guard against.

## 15. Authentication

Every endpoint a client talks to directly requires a valid token: the WebSocket stream,
`submit-for-processing`, and the client SDK's fallback ingest endpoint
(`client-audio-sdk-prd.md` §5, which authenticates the same way as described here). This
section is the authoritative spec for the token contract; `client-audio-sdk-prd.md` §6
describes the SDK's client-side *behavior* around it and should be read as consuming this,
not redefining it.

### 15.1 Token model

Short-lived **access token** plus a longer-lived **refresh token**, minted together — this is
deliberately similar to a standard OAuth access/refresh pattern rather than inventing
something novel:

- **Access token**: HMAC-based by default (signed by a secret only this service knows; a JWT
  is an acceptable substitute if that infrastructure already exists elsewhere in the stack).
  Default lifetime **2 hours** — chosen at the upper end of "at least an hour or two" to
  minimize refresh frequency without leaving a token valid so long that a compromised token
  is a lasting problem. Required on the WebSocket connection, `submit-for-processing`, and
  the fallback ingest endpoint.
- **Refresh token**: longer-lived, default **24 hours** (proposed — flagged in Open
  Questions, since the right value depends on realistic maximum session length, which isn't
  otherwise bounded in this system). Used only against `POST /v1/auth/refresh` (§7) to mint a
  new access token — never sent to any other endpoint. Non-rotating for the MVP: the same
  refresh token remains valid for repeated use until its own expiry, rather than issuing a
  new refresh token on every use. Refresh token rotation is a reasonable future hardening,
  not required for this build.
- Both are minted by `POST /v1/live-sessions` (§7) and returned alongside `session_id`.

### 15.2 Why the WebSocket connection refreshes its token explicitly

Worth stating the reasoning, since there's a plausible-sounding argument against building
this at all: a live WebSocket connection was already authenticated at handshake time, so
*in principle* the connection staying open could be treated as ongoing proof of
authentication, making an explicit refresh redundant. That reasoning doesn't hold up in
practice — connection-level failure modes (silent drops a server doesn't immediately detect,
reconnects, proxies or load balancers that don't reliably preserve handshake-time context)
mean "the connection is still open" isn't a reliable substitute for "the credential backing
it is still valid and known to be." So the client proactively refreshes anyway:

- Before its current access token expires, the client sends
  `{ "type": "auth_refresh", "access_token": "<new token>" }` over the already-open
  connection (having obtained that new token from `POST /v1/auth/refresh` using its refresh
  token). `live-gateway` validates it and updates the session's currently-trusted token
  without dropping the connection.
- This is purely an in-band credential swap — it must never require a reconnect, since the
  whole point is avoiding disruption to an in-progress live session.
- The fallback ingest endpoint has no persistent connection to refresh in-band — it's plain
  stateless HTTP, so the client simply attaches whatever access token it currently holds
  (refreshed via the same `POST /v1/auth/refresh` call) as `Authorization: Bearer` on each
  request, per `client-audio-sdk-prd.md` §5.

### 15.3 Passing the access token to the WebSocket handshake

Browsers' native `WebSocket` API cannot set custom headers on the handshake, so
`Authorization: Bearer` isn't available for the initial connection the way it is for plain
HTTP. Pass the initial access token as a query parameter on the `wss://` URL (§7) — this is a
client-side constraint, not a server design choice, but the server needs to accept the token
this way for the initial handshake regardless of how §15.2's in-band refresh works
afterward.

## 16. WebTransport — documented for future consideration, not built now

This system's transport decision is WebSocket, made deliberately (§2). This section exists so
that decision, and the alternative considered, stay documented rather than re-litigated later
— it is explicitly **not** a build item.

### 16.1 What it would offer over WebSocket

WebTransport runs over HTTP/3/QUIC and offers reliable, ordered streams with the same
delivery guarantees as WebSocket/TCP, plus the option of unreliable datagrams (which this
system would never use — see §16.3). The two concrete advantages relevant to this system's
actual shape, if it were ever adopted:

- **No head-of-line blocking across independent streams.** A single WebSocket is one ordered
  TCP byte stream — a lost packet carrying audio data stalls everything behind it, including
  unrelated time-sensitive events like a `correction` or `turn_end` message. QUIC streams are
  independent, so a hypothetical future design could open one reliable stream for audio
  uplink and a separate reliable stream for event downlink, and a hiccup on one would never
  delay the other.
- **QUIC connection migration.** A QUIC connection is keyed by connection ID, not IP:port, so
  a client changing networks mid-session (wifi to cellular) can often preserve the same
  logical connection rather than the hard break TCP forces. Relevant to mobile clients
  specifically.

As of early 2026, WebTransport reached Baseline browser support (Chrome, Edge, Firefox, and
Safari as of version 26.4/March 2026) — it's no longer blocked by the Safari/iOS gap that made
it a non-starter for consumer-facing work until recently. On the server side, since this
system is built in Rust, `quinn` (QUIC) plus `wtransport` (WebTransport on top of it) is the
natural pairing if this is ever picked up. The specification itself is still a W3C Working
Draft, and server library implementations occasionally lag a draft revision behind what
browsers ship — a real caveat against adopting it prematurely.

### 16.2 How it would map onto this system, if built

Two independent reliable QUIC streams per session, replacing the single WebSocket, carrying
exactly the same message content already specified in §7 — this section changes transport,
not protocol:

- One reliable stream, client → server: audio chunks, same framing as
  `client-audio-sdk-prd.md` §4.2.
- One reliable stream, server → client: the same JSON events already defined in §7
  (`turn_start`, `partial`, `final`, `turn_end`, `correction`, `ack`, `auth_refresh`
  responses).

Only reliable streams — never WebTransport's unreliable datagrams. Using datagrams would
reintroduce exactly the kind of data loss this whole system (including
`client-audio-sdk-prd.md`'s dual-path/OPFS design) was built to avoid.

### 16.3 Why MoQ was considered and set aside, not just WebTransport left alone

Media over QUIC (MOQT) is a separate, higher-level protocol built on top of WebTransport/QUIC
— not an alternative to it. Its actual purpose is publish/subscribe fan-out through relays
(one broadcaster, many viewers, cached and distributed efficiently across a relay network) —
the IETF draft explicitly leverages "partial reliability," letting relays drop stale
groups/objects under network pressure, because its motivating use case is live video
broadcast where a viewer who's fallen behind should be dropped forward to the current moment
rather than forced to catch up. This system's topology is one client talking to one of this
system's own servers — none of MoQ's relay/fan-out value applies, and its partial-reliability
default philosophy is the opposite of what this system needs. Not adopted, and not treated as
a future item the way WebTransport is in §16.1–§16.2.