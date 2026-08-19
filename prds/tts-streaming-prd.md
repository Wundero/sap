# TTS streaming service — build spec for Claude Code

This system takes source text (from an admin's server, either a single request or an
incrementally-arriving stream) and delivers synthesized speech to an end-user client with the
same low-latency, self-hosted posture as the rest of this project. It's usable standalone
(an admin requesting TTS for a notification, independent of any conversation) and as the
audio-output half of `voice-agent-prd.md`'s conversational flows — that document's barge-in
detection depends on this system exposing a cancellation hook (§5). As with the other
documents: every "Requirement" is something to build, every "Assumption" is something to
flag back if wrong, and every "Open question" needs an answer before an irreversible choice.

## 1. Goals

- Synthesize speech from text and stream audio to a client with low latency — comparable in
  spirit to the sub-second targets elsewhere in this project, not a batch/offline TTS job.
- Detect the language of the input text automatically, with an explicit override param for
  when the caller already knows it.
- Model selection is automatic and tiered: prefer Qwen3-TTS (1.7B) when the detected/specified
  language is within its coverage; fall back to Chatterbox-Multilingual V3 otherwise (§4.2).
- Agent-style voice only — **not** a goal to sound like a specific real person. Voice cloning
  is explicitly out of scope (§2), even though both underlying models support it.
- Support both standalone use (a direct API call, response delivered to the caller) and
  conversation-attached use (audio delivered into an active `voice-agent-prd.md` conversation's
  client stream instead).
- Support cancelling an in-flight synthesis/stream, specifically to serve
  `voice-agent-prd.md`'s barge-in cancellation hook.

## 2. Non-goals

- **Voice cloning.** Both Qwen3-TTS and Chatterbox-Multilingual support cloning a voice from a
  reference sample; this system deliberately never exposes that capability — only preset/
  designed agent voices. Don't wire up a `reference_audio` parameter anywhere in this system's
  API, even though the underlying models would accept one.
- Agent reasoning or deciding *what* to say — that's the admin's own system (see
  `voice-agent-prd.md` §2/§3); this system only turns given text into audio.
- Text generation, LLM calls, or any content decisions of any kind.

## 3. Relationship to the other documents

- **`voice-agent-prd.md`**: that system's admin-side agent logic calls this system's API
  directly when it decides to speak, targeting a conversation's client stream (§5). Barge-in
  detection there depends on this system's cancellation endpoint (§5) existing and actually
  stopping audio delivery promptly.
- Deployed alongside the same Redis/shared-volume/Swarm infrastructure as the rest of this
  project — no new infrastructure category, just new services within the existing stack.

## 4. Architecture

### 4.1 Language detection and override

Run a lightweight text-based language-ID pass on the input text before model selection,
unless the request supplies an explicit `language` override, in which case skip detection
entirely and use the supplied value. This is a text classification problem, not an audio
one — a small, fast text-LID model or library is sufficient; don't reach for anything
audio-related here.

### 4.2 Model selection and routing

Two-tier, mirroring the fast/fallback pattern already established for live ASR in
`live-transcription-prd.md` §4.2:

- **Primary — `tts-primary`**: Qwen3-TTS (1.7B), served via vLLM-Omni (the same serving
  family already used for `asr-primary` in `transcription-pipeline-prd.md`, extended to its
  TTS-serving mode). Used whenever the detected/specified language is within Qwen3-TTS's
  supported set. Use its **CustomVoice** mode (preset speakers) — never its voice-cloning
  ("Base") mode, per §2.
- **Fallback — `tts-fallback`**: Chatterbox-Multilingual V3, in its own serving container
  (not vLLM-Omni — confirm current support before assuming it fits that serving stack; this
  model family isn't confirmed there, unlike the primary). Used whenever the language isn't in
  Qwen3-TTS's coverage. Supported languages per the model's own documentation: Arabic,
  Danish, German, Greek, English, Spanish, Finnish, French, Hebrew, Hindi, Italian, Japanese,
  Korean, Malay, Dutch, Norwegian, Polish, Portuguese, Russian, Swedish, Swahili, Turkish,
  Chinese — plus dedicated single-language finetunes for zh-cmn, es-mx-latam, pt-br, es-es,
  pt-pt, and hi; prefer the matching finetune over the general multilingual checkpoint when
  one exists for the detected language. Preset-voice mode only, per §2.
- **Neither tier covers the language**: treat as an explicit error (a clear "language not
  supported by either configured model" response) rather than silently falling back to a
  third option or producing low-quality output — don't guess.

### 4.3 Streaming delivery

Audio is delivered as it's synthesized, not generated-then-sent-whole — both models support
incremental/streaming output through vLLM-Omni's speech API (primary) and Chatterbox's own
streaming mode (fallback). Two delivery targets, selected by the request (§7):

- **Standalone**: audio streams back as the direct response to the API call (chunked HTTP or
  a dedicated WebSocket — pick whichever fits your gateway framework's streaming story most
  cleanly, this doesn't need to match `live-transcription-prd.md`'s transport choices).
- **Conversation-attached**: audio streams into the target conversation's existing
  client-facing WebSocket (`voice-agent-prd.md` §7's `client-stream`) as binary agent-audio
  frames, multiplexed alongside that connection's existing JSON transcript events — the
  client needs to distinguish frame types (binary audio vs. JSON event) on that connection,
  which is already true of that document's design and not a new requirement introduced here.

### 4.4 Cancellation

```
POST /v1/tts/stream/{tts_request_id}/cancel
  -> 200 { "status": "cancelled" }
```

Every synthesis request gets a `tts_request_id` (returned immediately on request accept, not
only on completion) specifically so it can be targeted for cancellation before it finishes —
this is what `voice-agent-prd.md` §5.3 calls on barge-in. Cancellation should stop both
further synthesis work and further audio delivery to the target client promptly — a
cancelled request that keeps streaming audio for another second defeats the point.

## 5. API surface

```
POST /v1/tts/stream
  json fields:
    text: string                        # required
    language: string | null             # override; skips detection (§4.1) when present
    voice: string                       # preset voice id -- see §6
    conversation_id: string | null      # if present, deliver into that conversation's
                                          # client-stream (§4.3) instead of returning directly
  -> 202 { "tts_request_id": "..." }
     (then: streamed audio via whichever delivery path §4.3 selected)

POST /v1/tts/stream/{tts_request_id}/cancel
  -> 200 { "status": "cancelled" }
```

## 6. Voice presets

Both `tts-primary` and `tts-fallback` ship with their own preset/designed voices (Qwen3-TTS's
CustomVoice speaker set, Chatterbox-Multilingual's preset voices) — this system needs a
`voice` catalog mapping a stable voice id to the right preset on whichever model tier actually
handles a given request, since the same requested `voice` may need to resolve differently
depending on whether primary or fallback ends up serving the language. Building out the
actual voice catalog content (which presets, how they're named) is flagged in Open Questions
rather than decided here.

## 7. Assumptions (flag back if wrong, don't silently override)

- Chatterbox-Multilingual V3's serving story is a standalone container, not vLLM-Omni — this
  should be confirmed against that model's actual current deployment options before building,
  since vLLM-Omni's confirmed-supported model list (Qwen3-TTS, Fish Speech S2 Pro, Voxtral
  TTS, CosyVoice3, and a few others) didn't include it as of this document's writing.
- Text-based language-ID is sufficient for §4.1 — no audio-based signal is available or
  needed at this stage, since detection runs on the source text before any synthesis happens.
- A language not covered by either model tier is a hard error, not a silent degraded fallback.
- Voice cloning stays fully unexposed at the API level (§2) even though both underlying models
  support it — this is a product decision to enforce at this system's boundary, not something
  to leave available "just in case."

## 8. Open questions for me (ask before deciding)

- The actual voice catalog (§6): how many preset voices, what they're named/described, and
  how a `voice` id resolves consistently when a request could be served by either model tier
  depending on language. This needs real content decisions, not just the routing mechanism.
- Confirm Chatterbox-Multilingual V3's current self-hostable serving path (§7) before
  committing to the standalone-container assumption — worth a fresh check against that
  project's deployment docs given how quickly this space has been moving.
- Standalone delivery transport (§4.3): chunked HTTP vs. a dedicated WebSocket for non-
  conversation-attached requests — either works, needs a pick based on whatever's most
  natural in the chosen server framework rather than a strong requirement either way.