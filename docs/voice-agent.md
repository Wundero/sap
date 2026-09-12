# Voice Agent Gateway

The voice agent is a conversational layer over the live transcription pipeline. It
wraps one live session in a small state machine, gates listening behind an optional
wake phrase, and fans two parallel WebSocket streams: a client stream (transcripts +
agent audio) and an admin stream (the same transcripts plus conversation-control
events). The service is implemented in `services/voice-agent-gateway/`.

The crate is deliberately thin. It holds no LLM orchestration, no agent reasoning,
and no TTS synthesis. Those responsibilities live with the admin's own server, which
is reached only through the admin-facing WebSocket stream.

## Relationship to a live session

`POST /v1/conversations` wraps a single live session:

1. The gateway calls the live gateway's `POST /v1/live-sessions` with the request
   body (no auth header), forwarding the flattened session fields verbatim.
2. It stores the returned live `session_id` and the live `access_token` server-side
   in the conversation record. Neither is exposed to the conversation's own clients.
3. It mints conversation-scoped access and refresh tokens (via `sap-auth`).
4. A bridge task connects to the live gateway's WebSocket stream as an extra client
   and subscribes to the Redis pub/sub channel `conversation:{id}:agent_audio` for
   agent audio published by the TTS gateway.

The conversation's own client/admin streams authenticate with the conversation-scoped
tokens, never the underlying live session token.

## State machine

Three states, defined in `state.rs`:

```
listening_for_wake ──> conversation_active ──> stopped
       │
       └──────────────────────────────────────> stopped
```

- `listening_for_wake`: audio streams in; wake-phrase matching runs; nothing else is
  emitted.
- `conversation_active`: normal turn-based behavior plus barge-in, turn-taking, and
  end-of-thought monitoring.
- `stopped`: terminal. No further audio processing. The underlying live session is
  unaffected.

Allowed transitions (and only these):

| From | To |
|---|---|
| `listening_for_wake` | `conversation_active` |
| `listening_for_wake` | `stopped` |
| `conversation_active` | `stopped` |

`stopped` is terminal: no transition out of it. If `wake_phrases` is empty or absent,
the conversation starts directly in `conversation_active`, skipping wake-phrase gating.

Records persist to Redis as a hash at key `conversation:{id}` with a single `record`
field holding the JSON-serialized `ConversationRecord`.

## Routes

| Method | Path | Auth | Behavior |
|---|---|---|---|
| `GET` | `/health` | none | Liveness probe, `200 {"status":"ok"}`. |
| `POST` | `/v1/conversations` | none | Create a conversation. Returns `201`. |
| `GET` | `/v1/conversations/{id}/client-stream` | `?access_token=` | WebSocket upgrade (client stream). |
| `GET` | `/v1/conversations/{id}/admin-stream` | `?access_token=` | WebSocket upgrade (admin stream). |
| `POST` | `/v1/conversations/{id}/stop` | Bearer | Stop the conversation. |
| `POST` | `/v1/auth/refresh` | none | Mint a fresh access token from a refresh token. |

### `POST /v1/conversations`

Request body:

- `wake_phrases` (optional list of strings): configured wake phrases. Empty or absent
  skips `listening_for_wake`.
- `wake_phrase_tolerance` (optional float, `0.0..=1.0`): fuzzy-match tolerance as a
  fraction of phrase length.
- `end_of_thought_mode` (optional string, `signal_only` or `auto_stop`).
- `end_of_thought_silence_threshold_seconds` (optional float, `>= 0`).
- `barge_in_auto_cancel` (optional bool): whether barge-in proactively cancels
  in-flight TTS.

Every remaining key is flattened and forwarded verbatim to the live gateway's
`POST /v1/live-sessions` (for example `num_speakers`, `rolling_correction`). The
conversation fields themselves are not forwarded.

Validation rejects `wake_phrase_tolerance` outside `0.0..=1.0` and a negative
`end_of_thought_silence_threshold_seconds` with `400`.

Response `201`:

```json
{
  "conversation_id": "...",
  "session_id": "...",
  "access_token": "...",
  "refresh_token": "...",
  "admin_stream_url": "ws://host:8091/v1/conversations/{id}/admin-stream"
}
```

`admin_stream_url` is built from `PUBLIC_BASE_URL` plus the admin-stream path. The
client-stream URL is not returned; clients construct it the same way with
`client-stream`.

### `POST /v1/conversations/{id}/stop`

Bearer-authenticated. The bearer token's session id must match the conversation id
(`session_id_mismatch` returns `401`). Responses:

- `200 {"status":"stopped"}` when the stop was applied, including when the
  conversation was already terminal (idempotent).
- `404 {"error":"conversation_not_found"}` when the conversation does not exist.
- `401 {"error":"unauthorized", "reason":"session_id_mismatch"}` on token mismatch.

Stopping transitions state to `stopped`, broadcasts `stopped`, and signals the bridge
to stop. It does not close or submit the underlying live session.

### `POST /v1/auth/refresh`

Request `{"refresh_token": "..."}`. Returns `200 {"access_token": "..."}` or `401`
`{"error":"invalid_refresh_token"}`.

## Streams and authentication

Both stream endpoints take `?access_token=` as a query parameter and validate it with
`validate_ws_token` against the conversation id before upgrading. Failures map to
`401` with reasons `missing_token`, `session_id_mismatch`, `invalid_token`, or
`conversation_stopped`; an unknown conversation returns `404`.

The client stream also supports in-band token refresh: a client may send a text
message `{"type":"auth_refresh","access_token":"..."}`; on success the server is
silent, on failure it replies `{"type":"auth_refresh_error","reason":"..."}`. Refresh
is rate-limited to once per 30 seconds per connection (`rate_limited`).

Client audio flows in as WebSocket binary frames; the bridge relays each frame to the
live session.

## Events (server → client)

All events are JSON-tagged with a `"type"` field (`snake_case`).

Conversation-level events:

| Type | Fields | Delivered to |
|---|---|---|
| `wake_detected` | `matched_phrase` (the original configured phrase) | client + admin |
| `barge_in` | none | admin only |
| `end_of_thought` | none | admin only |
| `stopped` | none | client + admin |

Forwarded live transcript events (from `sap-live-core::events`, serialized as-is),
sent to both streams only while the conversation is `conversation_active`:

- `turn_start`
- `partial_text`
- `final_text`
- `turn_end`
- `correction`

Live `ack`, `stream_ack`, and `auth_refresh` events are consumed internally and not
forwarded.

During `listening_for_wake`, transcript events are not forwarded. When a wake phrase
matches on a `partial_text` or `final_text`, only `wake_detected` is emitted; the
triggering partial/final is not forwarded.

Agent audio reaches the client stream only as WebSocket binary frames, never as JSON.
The admin stream does not receive agent audio.

## Admin commands (admin → server)

The admin stream sends JSON-tagged text frames, discriminated by `"type"`:

| Type | Fields |
|---|---|
| `stop_conversation` | none (equivalent to `POST /v1/conversations/{id}/stop`) |
| `cancel_agent_audio` | `tts_request_id` (string) |
| `agent_audio_started` | `tts_request_id` (string) |
| `agent_audio_ended` | none |

Unknown or malformed commands are ignored. `agent_audio_started` and
`agent_audio_ended` are additive: because Phase 20 publishes raw audio bytes with no
`tts_request_id`, the admin announces when agent audio playback starts and ends so the
bridge can track the in-flight request for barge-in auto-cancel.

## Wake-phrase matching

Matching runs in `wake.rs` over the text of `partial_text` and `final_text` events.
The algorithm:

1. Normalize both the phrase and the candidate text: lowercase, collapse
   non-alphanumeric runs to a single space, trim.
2. An empty normalized phrase never matches; empty text never matches.
3. Fast path: if the normalized text contains the normalized phrase, it matches.
4. Otherwise compute the minimum Levenshtein distance between the phrase and every
   substring window of the text whose character length is within
   `[phrase_len - allowed, phrase_len + allowed]`, where
   `allowed = ceil(tolerance * phrase_len)` and `tolerance` is clamped to
   `0.0..=1.0`. Match when `min_distance <= allowed`.

`tolerance == 0.0` degenerates to exact containment (fast path only). When
`allowed >= phrase_len` the window search is skipped, so a tolerance of `1.0` still
requires containment rather than matching arbitrary short unrelated text. On a match
the original configured phrase is returned (not the normalized form), and is the value
carried in `wake_detected.matched_phrase`. Default tolerance is `0.3`.

## Barge-in and auto-cancel

Barge-in detects a VAD speech-onset edge while agent audio is active. The always-on
VAD (`earshot`) frames incoming PCM (256 samples, 16 ms at 16 kHz, threshold `0.5`)
and reports only the silence → speech onset edge.

Agent-audio-active is inferred two ways: from pub/sub agent-audio payloads (with a
1000 ms no-audio tail) or from the admin's `agent_audio_started` / `agent_audio_ended`
commands. On a speech onset while agent audio is active, the bridge emits `barge_in`
(admin only) immediately. If `barge_in_auto_cancel` is true and the in-flight
`tts_request_id` is known (set via `agent_audio_started`), the bridge POSTs
`{TTS_GATEWAY_URL}/v1/tts/stream/{id}/cancel`.

## Turn-taking

Turn-taking reuses the live pipeline's `turn_end` signal: a `turn_end` resets the
end-of-thought silence timer, and a `turn_start` clears it. Barge-in is the mechanism
for interrupting the agent mid-turn; the conversation does not itself synthesize or
schedule agent turns.

## End-of-thought

End-of-thought uses an elapsed-silence heuristic, distinct from a single turn ending:
once `end_of_thought_silence_threshold_seconds` of silence elapse after a `turn_end`
with no new `turn_start`, the tracker fires once per silence period. The tick interval
is 100 ms.

Two modes:

- `signal_only` (default): emits `end_of_thought` (admin only); the conversation stays
  active until an explicit stop.
- `auto_stop`: transitions the conversation to `stopped` (emitting `stopped`) instead.

Default threshold is 8.0 seconds. The semantic transcript-based end-of-thought model
is a future upgrade, not implemented here.

## Configuration

| Variable | Default | Purpose |
|---|---|---|
| `PORT` | `8091` | HTTP bind port. |
| `LIVE_GATEWAY_URL` | `http://localhost:8090` | Live gateway base URL. |
| `TTS_GATEWAY_URL` | `http://localhost:3120` | TTS gateway base URL (for auto-cancel). |
| `PUBLIC_BASE_URL` | `ws://localhost:8091` | Advertised WebSocket base URL. |
| `VOICE_AGENT__DEFAULT_WAKE_PHRASE_TOLERANCE` | `0.3` | Default wake tolerance. |
| `VOICE_AGENT__DEFAULT_END_OF_THOUGHT_SILENCE_SECONDS` | `8.0` | Default end-of-thought silence threshold. |
| `VOICE_AGENT__BARGE_IN_AUTO_CANCEL_DEFAULT` | `true` | Default for `barge_in_auto_cancel`. |

`redis_url` comes from `sap-core::config::SapConfig` (falling back to
`redis://127.0.0.1:6379/`).

## Notes and caveats

- There is no Docker Compose or Docker Stack service entry for `voice-agent-gateway`
  yet. It runs as a standalone binary.
- `stopped` may be broadcast twice: once by the explicit stop or auto-stop path and
  again by the bridge teardown that runs when the bridge loop exits.
- Stopping a conversation does not close or submit the underlying live session; its
  lifecycle is unaffected.
- The crate performs no LLM/agent reasoning or synthesis. It only relays audio,
  transcripts, and control events.

## Related specifications

- [prds/voice-agent-prd.md](../prds/voice-agent-prd.md): voice agent PRD.
- [plans/21-voice-agent.md](../plans/21-voice-agent.md): voice agent implementation plan.
