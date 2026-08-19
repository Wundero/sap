# Phase 21: Voice Agent / Conversational Mode

**Goal**: Build the conversational layer from `voice-agent-prd.md` on top of the live pipeline (Phase 12–19): wake-phrase-gated listening with fuzzy matching, a `listening_for_wake → conversation_active → stopped` state machine, dual transcript delivery to client + admin/agent streams, barge-in detection with TTS cancellation (Phase 20), turn-taking and end-of-thought prediction, and an explicit stop API. The admin's own agent logic stays entirely external, reached only via the admin-facing WebSocket.

**Dependencies**: Phase 12–19 (live session model, turn detection, LID routing, dual-tee, events, auth, multi-stream), Phase 20 (TTS cancellation endpoint + conversation-attached delivery contract).

**PRD**: `prds/voice-agent-prd.md`

**Estimated time**: 8–12 hours

---

## Scope

| Area | Notes |
|---|---|
| Conversation | wraps exactly one underlying live `session` (Phase 12); reuses all session capabilities unchanged (§3) |
| Wake phrases | fully customizable per conversation, admin-supplied, fuzzy match (edit-distance/phonetic, tunable tolerance); no fixed vocabulary, no training (§4.1) |
| State machine | `listening_for_wake → conversation_active → stopped` (§4.2) |
| Turn-taking | reuse live turn-end detection — no new detector, just a new admin-stream consumer (§4.3) |
| Barge-in | same always-running VAD, interpreted during agent-audio playback; emit `barge_in` immediately + optional proactive TTS cancel (§5) |
| End-of-thought | silence/turn-count heuristic baseline; `auto_stop` vs `signal_only` outcomes (§4.4) |
| Admin hook | separate WebSocket, full dual delivery of transcript + conversation events (§6) |
| **Explicit non-goals** | no agent reasoning/LLM orchestration, no TTS synthesis, no live-machinery reimplementation, no wake-word model training (§2) |

---

## Architecture Flow (this phase)

```
POST /v1/conversations
    { wake_phrases?, wake_phrase_tolerance?, end_of_thought_mode?, end_of_thought_silence_threshold_seconds?,
      ...every live session-creation field reused as-is }
    → wraps a live session (Phase 12) + conversation state
    → { conversation_id, session_id, access_token, refresh_token, admin_stream_url }

wss://.../v1/conversations/{id}/client-stream     # live client stream + conversation events + agent audio
wss://.../v1/conversations/{id}/admin-stream      # full dual delivery (§6)
POST /v1/conversations/{id}/stop                   # → 200 { "status": "stopped" }
```

```
        ┌─────────────────────────────────────────────────────────┐
        │  voice-agent-gateway (NEW service, wraps live-gateway)  │
        │                                                         │
        │  ┌────────────────┐   ┌───────────────────────────────┐ │
        │  │ state machine   │   │ dual delivery                  │ │
        │  │ listening_for_  │   │  transcript (client shape)     │ │
        │  │ wake → active   │──▶│  + conversation events         │ │
        │  │ → stopped       │   │  → BOTH client & admin stream  │ │
        │  └────────────────┘   └───────────────────────────────┘ │
        │                                                         │
        │  wake-phrase fuzzy match (over fast-tier partials)      │
        │  barge-in detection (VAD during agent-audio playback)   │
        │  end-of-thought heuristic (silence/turn-count)          │
        └─────────────────────────────────────────────────────────┘
              │                        │                     │
              ▼                        ▼                     ▼
        live-gateway (turns/LID)   tts-gateway (Phase 20)   admin server (external agent)
        (Phase 12–19)              cancel + agent audio     (tool calls, reasoning — NOT built here)
```

---

## Task Dependency Graph

```
T1 (conversation state machine) ────────────────────────────┐
T2 (wake-phrase fuzzy match) ──┐                             │
                                ├──> T4 (dual delivery: client + admin streams)
T3 (reuse turn-end → turn-taking signal) ────────────────────┘
T5 (barge-in + TTS cancel hook) ─────────────────────────────┤
T6 (end-of-thought prediction) ──────────────────────────────┤
                                                             ├──> T7 (conversation API: create/stop)
                                                             └──> T8 (E2E tests)
```

Wave 1 (parallel): T1, T2, T3, T5, T6 (all independent of each other, blocked only on Phase 12–20).
Wave 2: T4 (needs T1+T2+T3), T7 (needs T1+T4+T6).
Wave 3: T8 (needs everything).

---

## Detailed Tasks

### Task 1: Conversation state machine

- **WHERE**: `services/voice-agent-gateway/src/state.rs` (NEW), `services/voice-agent-gateway/src/main.rs`
- **HOW** (§4.2): Conversation wraps one live session (Phase 12) + conversation state in Redis (`conversation:{id}` hash). States:
  - `listening_for_wake`: audio streams in, wake matching runs, nothing else — no turns emitted to client/admin, no agent interaction.
  - `conversation_active`: normal turn-based behavior (live §4.3) + barge-in + turn-taking + end-of-thought; events flow to both streams.
  - `stopped`: terminal; no further audio processing; the underlying live session lifecycle (close, `submit-for-processing`, retention) is unaffected.
  - Transitions: `listening_for_wake --(wake matched)--> conversation_active`; `conversation_active --(end-of-thought auto-stop | explicit stop)--> stopped`.
  - If `wake_phrases` is empty/absent, skip `listening_for_wake` and start in `conversation_active`.
- **Category**: `unspecified-high` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test -p voice-agent-gateway` — state transitions incl. skip-wake; stopped is terminal; underlying session unaffected by `stopped`.

### Task 2: Wake-phrase detection (fuzzy match over fast-tier ASR)

- **WHERE**: `services/voice-agent-gateway/src/wake.rs` (NEW)
- **HOW** (§4.1): During `listening_for_wake`, run the existing fast-tier streaming ASR continuously and fuzzy-match each partial/final span against the configured phrase list — edit-distance (Levenshtein) or phonetic similarity with a tunable tolerance (`wake_phrase_tolerance`, conservative default). No dedicated keyword-spotter, no training. Document the compute-for-customizability tradeoff in `DISCOVERIES.md` (§8). Emit `wake_detected { matched_phrase }` on a match.
- **Category**: `ultrabrain` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test -p voice-agent-gateway` — exact + near-match ("Alexa"-like vs noisy) within tolerance; below-tolerance non-match; tolerance knob respected.

### Task 3: Turn-taking signal (reuse turn-end)

- **WHERE**: `services/voice-agent-gateway/src/events.rs` (NEW)
- **HOW** (§4.3): A user turn ending *is* the turn-taking signal. Consume the live pipeline's existing `turn_end` event (Phase 13) and forward it to the admin stream as the "user is done, your turn to respond" signal — no new detection mechanism, just a new consumer.
- **Category**: `quick` | Skills: [`programming`]
- **Verify**: `cargo test -p voice-agent-gateway` — live `turn_end` is forwarded as admin-stream `turn_end` event.

### Task 4: Dual delivery — client + admin streams

- **WHERE**: `services/voice-agent-gateway/src/dual.rs` (NEW)
- **HOW** (§6): A separate admin WebSocket (`wss://.../v1/conversations/{id}/admin-stream`) that the admin's server connects to. The admin stream receives the **same transcript events** the client receives (partial/final text, turn boundaries — full dual delivery, not a subset) plus conversation-specific events:
  ```
  { "type": "wake_detected", "matched_phrase": "..." }
  { "type": "turn_start" }
  { "type": "transcript", "text": "...", "final": bool, ... }   # same shape as client stream
  { "type": "turn_end" }                                        # turn-taking, §4.3
  { "type": "barge_in" }                                        # §5
  { "type": "end_of_thought" }                                  # signal-only mode only, §4.4
  ```
  Admin → server commands: `{ "type": "stop_conversation" }` (≡ `POST /stop`), `{ "type": "cancel_agent_audio", "tts_request_id": "..." }`.
- **Category**: `unspecified-high` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test -p voice-agent-gateway` — full transcript mirrored to admin stream; conversation events present; admin commands parsed and dispatched.

### Task 5: Barge-in detection + TTS cancellation hook

- **WHERE**: `services/voice-agent-gateway/src/barge_in.rs` (NEW)
- **HOW** (§5): While Phase 20 is actively streaming agent audio for this conversation, keep running the normal VAD/turn-start logic on incoming user audio concurrently — barge-in is the same always-running detection, interpreted differently during agent-audio playback. The moment user speech is detected during playback, emit `barge_in` to the admin stream **immediately** (not waiting for turn completion). **§5.3 cancellation hook**: proactively call `tts-gateway`'s `POST /v1/tts/stream/{id}/cancel` for the in-flight agent-audio stream. Default this to **configurable** (flag in Open Questions): ship `barge_in.auto_cancel = true` as default, overridable per conversation, since a never-cancel default reintroduces the latency this feature exists to avoid. Document the false-positive tradeoff in `DISCOVERIES.md`.
- **Category**: `ultrabrain` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test -p voice-agent-gateway` — `barge_in` emitted immediately on speech-during-playback; auto-cancel calls TTS cancel; auto_cancel=false only notifies.

### Task 6: End-of-thought prediction

- **WHERE**: `services/voice-agent-gateway/src/end_of_thought.rs` (NEW)
- **HOW** (§4.4): Distinct longer-timescale signal: configurable threshold on consecutive silent turns or total elapsed silence (`end_of_thought_silence_threshold_seconds`, conservative default) beyond a single turn gap. Two outcomes:
  - `auto_stop`: transition to `stopped` automatically.
  - `signal_only` (default): emit `end_of_thought` to admin stream; conversation stays `conversation_active` until an explicit stop. Default `signal_only` (never end without explicit confirmation).
  - Baseline heuristic ships first; semantic transcript-based model is a future upgrade (§8).
- **Category**: `unspecified-high` | Skills: [`programming`]
- **Verify**: `cargo test -p voice-agent-gateway` — silence threshold fires `end_of_thought`; `signal_only` keeps active; `auto_stop` stops; default is `signal_only`.

### Task 7: Conversation API (create / stop)

- **WHERE**: `services/voice-agent-gateway/src/main.rs`, `services/voice-agent-gateway/src/routes.rs` (NEW)
- **HOW** (§7):
  - `POST /v1/conversations` — accepts `wake_phrases`, `wake_phrase_tolerance`, `end_of_thought_mode`, `end_of_thought_silence_threshold_seconds`, plus **every** live session-creation field (Phase 12/16) reused as-is (not duplicated). Returns `{ conversation_id, session_id, access_token, refresh_token, admin_stream_url }` (auth per Phase 16).
  - `wss://.../v1/conversations/{id}/client-stream` — extends the live client stream with conversation-state events and agent-audio playback (binary frames from Phase 20).
  - `wss://.../v1/conversations/{id}/admin-stream` — §6.
  - `POST /v1/conversations/{id}/stop` → `200 { "status": "stopped" }`.
  - Reuse Phase 16 auth (access token on client/admin stream handshake; refresh in-band).
- **Category**: `unspecified-high` | Skills: [`programming`]
- **Verify**: `cargo test -p voice-agent-gateway` — create returns full shape; session fields round-trip into the wrapped live session; stop transitions to `stopped`; auth enforced on both streams.

### Task 8: E2E tests

- **WHERE**: `tests/e2e/voice_agent.rs` (NEW)
- **HOW** — scenarios:
  1. **Wake-gated flow**: create with `wake_phrases=["hey sap"]` → audio without wake → no turns; say wake phrase → `wake_detected` + transition to active → turns flow.
  2. **No wake phrases**: create without `wake_phrases` → starts `conversation_active` immediately.
  3. **Dual delivery**: transcript events appear identically on client + admin streams; admin-only events (`barge_in`, `end_of_thought`) appear only on admin stream.
  4. **Barge-in + cancel**: agent audio playing (Phase 20) → user speaks → `barge_in` emitted immediately + TTS cancel called → audio halts.
  5. **Turn-taking**: user `turn_end` forwarded to admin stream as the respond signal.
  6. **End-of-thought signal-only**: silence past threshold → `end_of_thought` on admin stream, conversation stays active; then explicit `stop` → `stopped`.
  7. **End-of-thought auto-stop**: `end_of_thought_mode=auto_stop` → silence → auto `stopped`.
  8. **Stop API**: `POST /stop` → `stopped`; underlying session still submittable (`submit-for-processing` works).
- **Category**: `deep` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test --test voice_agent` all pass; `cargo test --workspace` green.

---

## Acceptance Criteria

- [ ] Conversation state machine correct (wake-gated skip when no phrases); `stopped` terminal and doesn't affect the underlying session.
- [ ] Fuzzy wake-phrase match with tunable tolerance; no training, no fixed vocabulary.
- [ ] Turn-taking reuses live `turn_end` (no new detector).
- [ ] Full dual delivery to admin stream (transcript + conversation events); admin commands (`stop_conversation`, `cancel_agent_audio`) work.
- [ ] Barge-in emits immediately during agent-audio playback; configurable auto-cancel calls TTS cancel.
- [ ] End-of-thought heuristic ships; `signal_only` default, `auto_stop` supported.
- [ ] Conversation API reuses live session fields; auth enforced on both streams.
- [ ] No agent reasoning / LLM orchestration / TTS synthesis in this system.
- [ ] E2E suite (8 scenarios) green; clippy `-D warnings` clean.

## Commit Strategy

Branch: `phase-21-voice-agent`

Atomic commits:

1. `feat(voice-agent): conversation state machine wrapping a live session`
2. `feat(voice-agent): fuzzy wake-phrase detection over fast-tier ASR`
3. `feat(voice-agent): turn-taking signal via reused turn_end`
4. `feat(voice-agent): dual delivery — client + admin streams`
5. `feat(voice-agent): barge-in detection + configurable TTS auto-cancel`
6. `feat(voice-agent): end-of-thought heuristic (signal_only/auto_stop)`
7. `feat(voice-agent): conversation create/stop API`
8. `test(e2e): voice-agent suite (8 scenarios)`
