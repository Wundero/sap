# Voice agent / conversational mode — build spec for Claude Code

This system is a layer **on top of** `live-transcription-prd.md` — it does not replace or
duplicate that document's session model, turn detection, or language routing, it extends them
with conversation-level behavior: wake-phrase-gated listening, barge-in, turn-taking and
end-of-thought prediction, and an external hook so an admin's own agent (tool calls,
reasoning, whatever they build) drives the conversation while this system only handles the
audio/transcript plumbing. Rough target is feature parity with Deepgram's Voice Agent API,
achieved by composition with the existing live pipeline rather than a rebuild. As with the
other documents: every "Requirement" is something to build, every "Assumption" is something
to flag back if wrong, and every "Open question" needs an answer before an irreversible
choice.

## 1. Goals

- A `conversation` wraps an underlying live session (`live-transcription-prd.md`) with a
  state machine: optionally gated behind wake-phrase detection, then active turn-based
  listening, then stopped — either automatically or on command.
- Wake phrases are **fully customizable per session** — the admin supplies a list of phrases
  at conversation start, no training or fixed vocabulary. Detection is deliberately tolerant
  (fuzzy match), not exact-string.
- While active, this system streams transcript and conversation-state events to **both** the
  end-user client and a separate admin/agent-facing connection, simultaneously — the admin's
  own server consumes those events to drive whatever agentic logic it wants.
- **Barge-in**: if the user starts speaking while agent audio (from `tts-streaming-prd.md`,
  triggered externally by the admin's agent) is playing to the client, detect it and signal
  it immediately so the admin server can interrupt its own agent's response.
- **Turn-taking prediction**: signal when the user's turn has ended and it's the agent's turn
  to respond.
- **End-of-thought prediction**: signal when the conversation itself (not just one turn)
  appears to be over — configurable to either stop the conversation automatically or leave
  that decision to the admin server via an explicit stop call.
- The admin's own agent logic — tool calls, reasoning, memory, anything — is **entirely
  external** to this system, reached only via the admin-facing websocket. This system never
  runs, hosts, or calls an LLM/agent itself.
- An API to stop a conversation on demand, independent of end-of-thought detection.

## 2. Non-goals

- No agent reasoning, tool-calling, or LLM orchestration of any kind — that's the admin's own
  system, reached via §6.
- No TTS synthesis — that's `tts-streaming-prd.md`; this system only coordinates around it
  (barge-in needs to know agent audio is playing and be able to signal a stop).
- No reimplementation of live-transcription-prd.md's session/turn/language-routing/dual-tee
  machinery — this system calls into and extends it, not around it.
- No wake-phrase model training or a fixed wake-word vocabulary — see §4.1 for why this
  pushes toward a fuzzy-match-on-transcript approach rather than a dedicated keyword-spotting
  model.

## 3. Relationship to the other documents

- **`live-transcription-prd.md`**: a `conversation` (this document) is built on exactly one
  underlying live `session` (that document). Every session-level capability there — turn
  detection, language routing, dual-tee recording, `submit-for-processing`, authentication —
  applies unchanged; this document adds conversation-state behavior around it, not a parallel
  transport or a parallel session concept.
- **`tts-streaming-prd.md`**: the admin's agent, upon deciding to speak, calls that system's
  API directly to synthesize and stream agent audio to the client. This document's job is
  detecting when the user interrupts that audio (barge-in, §5) and being able to signal a
  cancellation (§5.3) — it does not initiate agent speech itself.

## 4. Architecture

### 4.1 Wake-phrase detection

Fully customizable phrases, admin-supplied per conversation, with tolerant (not exact)
matching — this combination rules out a traditional fixed-vocabulary keyword-spotting model
(those require training per phrase, which conflicts with "admin just enters phrases in the
API call"). Instead: during the `listening_for_wake` state (§4.2), run the same fast-tier
streaming ASR already used for normal conversation turns (`live-transcription-prd.md` §4.2)
continuously, and fuzzy-match each emitted partial/final span against the configured phrase
list (edit-distance or phonetic similarity, with a tunable tolerance threshold) rather than
requiring an exact match. This costs more continuous compute than a dedicated tiny wake-word
model would, in exchange for zero-shot customizability with no training step — a deliberate
tradeoff, flagged in Assumptions.

If no wake phrases are configured for a conversation, skip `listening_for_wake` entirely and
start in `conversation_active`.

### 4.2 Conversation state machine

```
listening_for_wake  --(wake phrase matched)-->  conversation_active
conversation_active  --(end-of-thought, auto-stop configured)-->  stopped
conversation_active  --(explicit stop call, §7)-->  stopped
```

- **`listening_for_wake`**: audio streams in, wake-phrase matching (§4.1) runs, nothing else
  happens — no turns emitted to the client/admin streams, no agent interaction possible yet.
- **`conversation_active`**: normal turn-based behavior per `live-transcription-prd.md` §4.3,
  plus this document's additions — barge-in detection (§5), turn-taking signals (§4.3),
  end-of-thought monitoring (§4.4) — and events flow to both client and admin streams (§6).
- **`stopped`**: terminal. No further audio processing; the underlying live session's own
  lifecycle (closing, `submit-for-processing`, retention) is unaffected by this state — a
  stopped conversation's session can still be submitted for accurate processing exactly as
  `live-transcription-prd.md` §5 already specifies.

### 4.3 Turn-taking prediction

This reuses `live-transcription-prd.md` §4.3's existing turn-end detection (VAD + silence
threshold, or a semantic turn-detector per that document's design discussion) directly — a
user's turn ending *is* the turn-taking signal: it's what tells the admin server "the user is
done, it's your turn to respond." No new detection mechanism is needed here, just a new
consumer (the admin stream, §6) of an event that already exists.

### 4.4 End-of-thought prediction

A distinct, longer-timescale signal from a single turn ending — this is "the conversation
itself seems finished," not "this utterance is finished." Baseline mechanism: a configurable
threshold on **consecutive silent turns or total elapsed silence** beyond a single turn gap
(e.g. no user speech for N seconds after the agent's response, or M consecutive turns with no
substantive content). A semantic model (evaluating transcript content for conversation-ending
cues — "goodbye," "that's all," etc.) is a reasonable future upgrade, mirroring the
turn-detector discussion in `live-transcription-prd.md`, but the baseline heuristic should
ship first.

Two configurable outcomes when end-of-thought fires (§7):
- **Auto-stop**: the conversation transitions to `stopped` automatically.
- **Signal-only**: an `end_of_thought` event is emitted to the admin stream, and the admin
  server decides whether to call the explicit stop API (§7) — the conversation stays
  `conversation_active` until it does.

## 5. Barge-in

- While `tts-streaming-prd.md` is actively streaming agent audio to the client for this
  conversation, this system continues running its normal speech-detection (VAD/turn-start
  logic) on incoming user audio concurrently — barge-in detection is not a separate listening
  mode, it's the same detection that's always running, now interpreted differently because
  agent audio happens to be playing.
- The moment user speech is detected during agent audio playback, emit a `barge_in` event to
  the admin stream (§6) **immediately** — don't wait for a full turn to complete, since the
  entire point is fast interruption.
- **§5.3 Cancellation hook**: this system can also proactively call `tts-streaming-prd.md`'s
  cancellation endpoint for the in-flight agent-audio stream the moment barge-in fires, rather
  than only notifying the admin server and waiting for it to react — this stops audio
  reaching the client faster than a round trip through the admin's own agent logic would.
  Whether this proactive cancellation is automatic-on-every-barge-in or itself
  admin-configurable is flagged in Open Questions — a always-cancel default risks cutting off
  agent audio the admin server didn't actually want interrupted (e.g. a deliberately-ignored
  false-positive barge-in), but a never-cancel default reintroduces the latency this feature
  exists to avoid.

## 6. Admin hook (external agent integration)

A separate WebSocket, distinct from the client-facing stream, that the admin's own server
connects to — this is the entire integration surface for external agent logic; this system
never calls out to an LLM or tool itself.

```
wss://.../v1/conversations/{id}/admin-stream
  server -> admin: JSON events, e.g.
    { "type": "wake_detected", "matched_phrase": "..." }
    { "type": "turn_start" }
    { "type": "transcript", "text": "...", "final": bool, ... }   # same shape as the
                                                                     # client-facing stream
    { "type": "turn_end" }                                        # turn-taking signal, §4.3
    { "type": "barge_in" }                                        # §5
    { "type": "end_of_thought" }                                  # only in signal-only mode, §4.4
  admin -> server: JSON commands, e.g.
    { "type": "stop_conversation" }        # equivalent to POST /v1/conversations/{id}/stop
    { "type": "cancel_agent_audio", "tts_request_id": "..." }   # explicit cancellation,
                                                                   # complementing §5.3
```

The admin stream receives the **same transcript events** the client receives (partial/final
text, turn boundaries) plus the conversation-specific events above — this is a genuine dual
delivery, not a subset or a summary, since the admin's agent logic needs full transcript
visibility to do anything useful with it.

## 7. API surface

```
POST /v1/conversations
  json fields:
    wake_phrases: string[] | null            # omit to skip listening_for_wake entirely
    wake_phrase_tolerance: float | null       # fuzzy-match threshold, see §4.1; conservative default
    end_of_thought_mode: "auto_stop" | "signal_only"    # default "signal_only"
    end_of_thought_silence_threshold_seconds: float | null   # conservative default, overridable
    # plus every live-transcription-prd.md §4.1/§7 session-creation field (num_speakers,
    # speaker_source, keyterms, rolling_correction, etc.) -- reused as-is, not duplicated
  -> { "conversation_id": "...", "session_id": "...", "access_token": "...",
       "refresh_token": "...", "admin_stream_url": "..." }   # auth per live-transcription-prd.md §15

wss://.../v1/conversations/{id}/client-stream    # extends live-transcription-prd.md's
                                                    # client stream with conversation-state
                                                    # events and agent audio playback
wss://.../v1/conversations/{id}/admin-stream     # see §6

POST /v1/conversations/{id}/stop
  -> 200 { "status": "stopped" }
```

## 8. Assumptions (flag back if wrong, don't silently override)

- Wake-phrase detection via continuous fast-tier ASR + fuzzy matching (§4.1) is an accepted
  compute-for-customizability tradeoff — a dedicated lightweight keyword-spotter would be
  cheaper per-conversation but can't support arbitrary admin-supplied phrases without a
  training step.
- End-of-thought detection ships as a silence/turn-count heuristic first; a semantic
  transcript-based model is a future upgrade, not required for this build.
- The admin stream (§6) receives full transcript content, not a filtered subset — the admin's
  agent needs complete visibility to function.
- A conversation maps to exactly one underlying live session — this document doesn't define
  multi-conversation-per-session or multi-session-per-conversation topologies.

## 9. Open questions for me (ask before deciding)

- Should barge-in-triggered TTS cancellation (§5.3) be automatic by default, or itself an
  admin-configurable behavior? Automatic is faster but can cancel audio the admin server
  didn't actually want stopped on a false-positive barge-in.
- Conservative default values for `wake_phrase_tolerance` and
  `end_of_thought_silence_threshold_seconds` — proposed as conservative-and-overridable
  following this project's established pattern, but no concrete numbers are set here; they
  need tuning against real wake-phrase and conversation audio rather than a guess.
- Should `end_of_thought_mode` default to `"auto_stop"` or `"signal_only"`? This document
  defaults to the more conservative `"signal_only"` (never end a conversation without either
  a real end-of-thought heuristic firing *and* explicit admin confirmation, or an explicit
  stop call) — confirm that's the right default versus optimizing for less admin-side
  plumbing with `"auto_stop"`.