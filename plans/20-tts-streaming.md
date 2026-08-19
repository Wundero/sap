# Phase 20: TTS Streaming Service

**Goal**: Build the text-to-speech streaming system from `tts-streaming-prd.md`: language detection with override, tiered model routing (Qwen3-TTS primary / Chatterbox-Multilingual V3 fallback), agent-voice-only presets, streaming delivery to both standalone callers and conversation-attached client streams, and an in-flight cancellation endpoint (the hook `voice-agent-prd.md` barge-in depends on).

**Dependencies**: Phase 02 (vLLM-Omni serving pattern + model-service Dockerfile pattern), Phase 19 (live client-stream event schema for conversation-attached delivery), Redis + shared volume (Phase 03). **Forward ref**: `voice-agent-prd.md` (Phase 21) consumes the cancellation endpoint and provides the conversation client-stream target — build standalone + cancellation first, wire conversation-attached delivery against the documented client-stream contract.

**PRD**: `prds/tts-streaming-prd.md`

**Estimated time**: 8–10 hours

---

## Scope

| Area | Notes |
|---|---|
| Language detection | text-based LID (lightweight text classifier), skip on explicit `language` override (§4.1) |
| Model routing | two-tier: `tts-primary` (Qwen3-TTS 1.7B, vLLM-Omni, **CustomVoice** preset mode only) vs `tts-fallback` (Chatterbox-Multilingual V3, standalone container). Uncovered language → **hard error** (§4.2) |
| Voice presets | stable `voice` id catalog resolving to per-tier presets (§6) |
| Delivery | standalone (streaming HTTP) + conversation-attached (binary agent-audio frames into a conversation's client-stream) (§4.3) |
| Cancellation | `POST /v1/tts/stream/{id}/cancel` (§4.4) |
| **Explicit non-goals** | voice cloning (never expose `reference_audio`), any agent reasoning / content decisions (§2) |

---

## Architecture Flow (this phase)

```
admin server (voice-agent's agent logic — Phase 21)
    → POST /v1/tts/stream
        { text, language?, voice, conversation_id? }
    → tts-gateway
        ├─ language detection (text LID) unless override
        ├─ model routing: in Qwen3-TTS coverage → tts-primary
        │                 else → tts-fallback
        │                 neither → 4xx "language not supported"
        ├─ mint tts_request_id (returned IMMEDIATELY, 202)
        └─ stream synthesized audio:
            ├─ standalone (conversation_id null):
            │     chunked HTTP response (audio/wav|opus) to caller
            └─ conversation-attached (conversation_id set):
                  binary agent-audio frames → conversation client-stream (Phase 21)

POST /v1/tts/stream/{tts_request_id}/cancel
    → stop synthesis + stop audio delivery promptly
    → 200 { "status": "cancelled" }
```

```
┌───────────────────────────────────────────────────────────────┐
│  tts-gateway (NEW service)                                    │
│    POST /v1/tts/stream          (accept + route + stream)     │
│    POST /v1/tts/stream/{id}/cancel (cancellation registry)    │
│                                                               │
│    ┌──────────────┐   ┌──────────────┐                        │
│    │ tts-primary   │   │ tts-fallback │   model-serving svcs  │
│    │ Qwen3-TTS     │   │ Chatterbox   │   (services/…)        │
│    │ vLLM-Omni     │   │ standalone   │                        │
│    │ CustomVoice   │   │ container    │                        │
│    └──────────────┘   └──────────────┘                        │
└───────────────────────────────────────────────────────────────┘
              │ conversation-attached delivery
              ▼
    voice-agent conversation client-stream (Phase 21)
```

---

## Task Dependency Graph

```
T1 (tts-primary: Qwen3-TTS CustomVoice via vLLM-Omni) ──┐
T2 (tts-fallback: Chatterbox-Multilingual V3) ──┐        │
T3 (text LID + override)  ──────────────────────┼────────┤
                                                 ├──> T5 (routing: tier selection + hard error)
T4 (voice preset catalog) ───────────────────────┘        │
                                                          ├──> T6 (standalone streaming delivery)
T7 (cancellation endpoint) ───────────────────────────────┤
T8 (conversation-attached delivery) ──────────────────────┘
                                                            └──> T9 (E2E tests)
```

Wave 1 (parallel): T1, T2, T3, T4, T7 (all independent).
Wave 2: T5 (needs T1–T4), T6 (needs T5), T8 (needs T5 + Phase 21 client-stream contract).
Wave 3: T9 (needs everything).

---

## Detailed Tasks

### Task 1: `tts-primary` — Qwen3-TTS (1.7B) via vLLM-Omni, CustomVoice mode

- **WHERE**: `services/tts-primary/` (NEW service, Dockerfile + src)
- **HOW** (§4.2): Serve Qwen3-TTS 1.7B through vLLM-Omni's TTS-serving mode (same serving family as `asr-primary`, extended to TTS). Expose a thin HTTP/streaming API: text in → streamed audio out. Use **CustomVoice** (preset speakers) mode only — never wire a `reference_audio`/cloning ("Base") path. Streaming output via vLLM-Omni's speech API. GPU scheduling via Swarm `generic_resources` (Phase 10 pattern); model weights baked at build time (airgapped, Phase 10 pattern).
- **Category**: `unspecified-high` | Skills: [`programming`, `debugging`]
- **Verify**: standalone `curl` a text → streamed audio returned; no `reference_audio` param accepted (rejected if sent); healthcheck independent of external network.

### Task 2: `tts-fallback` — Chatterbox-Multilingual V3

- **WHERE**: `services/tts-fallback/` (NEW service)
- **HOW** (§4.2 + §7): Chatterbox-Multilingual V3 in its **own standalone container** (not vLLM-Omni — flag back if its current serving path changed, per §8). Preset-voice mode only. Supports the documented language set (Arabic…Chinese + single-language finetunes zh-cmn, es-mx-latam, pt-br, es-es, pt-pt, hi); prefer matching finetune over general multilingual checkpoint when one exists for the detected language. Same text-in → streamed-audio-out interface as `tts-primary` so routing (Task 5) is tier-agnostic.
- **Category**: `unspecified-high` | Skills: [`programming`, `debugging`]
- **Verify**: streamed audio for a language outside Qwen3-TTS coverage; finetune preferred over general checkpoint for matching language; preset mode only.

### Task 3: Text language detection + override

- **WHERE**: `services/tts-gateway/src/lid.rs` (NEW), `services/tts-gateway/src/main.rs`
- **HOW** (§4.1): Lightweight **text**-based LID pass (small, fast text-LID model/library — not audio-based) run before model selection. If request supplies `language`, skip detection entirely and use the supplied value. Detection runs on the source text, before any synthesis.
- **Category**: `quick` | Skills: [`programming`]
- **Verify**: `cargo test -p tts-gateway` — explicit `language` skips LID; detection returns correct code for mixed sample strings; override wins over detection.

### Task 4: Voice preset catalog

- **WHERE**: `services/tts-gateway/src/voices.rs` (NEW), mounted config `voices.toml`
- **HOW** (§6): A `voice` catalog mapping a stable voice id → the correct preset on whichever tier handles the request. Same requested `voice` may resolve differently on primary vs fallback (each tier ships its own presets). Catalog is config-driven (mounted file, Phase 10 pattern), not baked. Actual preset content (how many, names/descriptions) is flagged as content work — ship a small placeholder set (2–3 ids) and the resolution mechanism; document in `DISCOVERIES.md` that real content is pending (§8).
- **Category**: `unspecified-low` | Skills: [`programming`]
- **Verify**: `cargo test -p tts-gateway` — voice id resolves per-tier; unknown voice id → clear error.

### Task 5: Model routing — tier selection + hard-error

- **WHERE**: `services/tts-gateway/src/route.rs` (NEW)
- **HOW** (§4.2): Given detected/specified language, select `tts-primary` if in Qwen3-TTS coverage, else `tts-fallback` if in Chatterbox coverage, else return an explicit error (`"language not supported by either configured model"`) — never silently degrade to a third option. Both tiers expose the same interface so routing is a single branch, not two code paths.
- **Category**: `quick` | Skills: [`programming`]
- **Verify**: `cargo test -p tts-gateway` — en/zh → primary; ar/tr → fallback; an unsupported language → hard error (no audio produced).

### Task 6: Standalone streaming delivery

- **WHERE**: `services/tts-gateway/src/main.rs`
- **HOW** (§4.3 standalone): `POST /v1/tts/stream` with `conversation_id: null` returns `202 { "tts_request_id" }` then streams audio as the direct chunked HTTP response (audio/wav or opus). Audio is delivered as synthesized (not buffered whole). Pick chunked HTTP over a dedicated WebSocket for standalone (simpler in axum; doesn't need to match live's transport). `tts_request_id` is minted and returned on accept, before completion.
- **Category**: `unspecified-high` | Skills: [`programming`]
- **Verify**: `curl -N` shows chunked audio arriving incrementally; `tts_request_id` returned before stream completes; correct `Content-Type`.

### Task 7: Cancellation endpoint

- **WHERE**: `services/tts-gateway/src/cancel.rs` (NEW)
- **HOW** (§4.4): `POST /v1/tts/stream/{tts_request_id}/cancel` → `200 { "status": "cancelled" }`. In-flight registry keyed by `tts_request_id` tracks active synthesis+delivery tasks. Cancellation stops **both** further synthesis and further audio delivery to the target client promptly (a cancelled request still streaming for another second defeats the point). This is what `voice-agent-prd.md` §5.3 calls on barge-in — latency-critical.
- **Category**: `unspecified-high` | Skills: [`programming`, `debugging`]
- **Verify**: start a long synthesis → cancel mid-stream → audio delivery halts within the latency budget (measure); cancel unknown id → 404.

### Task 8: Conversation-attached delivery

- **WHERE**: `services/tts-gateway/src/conversation.rs` (NEW)
- **HOW** (§4.3 conversation-attached): When `conversation_id` is set, stream synthesized audio into that conversation's client-facing WebSocket as **binary agent-audio frames**, multiplexed alongside the connection's existing JSON transcript events (the client distinguishes frame types — binary audio vs JSON event — already true of the voice-agent design, not new here). Implement against the Phase 21 conversation client-stream contract (documented target); end-to-end wiring + test completes in Phase 21. Until then, guard the code path behind the contract and unit-test the frame multiplexing in isolation.
- **Category**: `unspecified-high` | Skills: [`programming`, `debugging`]
- **Verify**: unit test — binary agent-audio frames correctly framed/multiplexed against a mock client-stream; end-to-end validated in Phase 21.

### Task 9: E2E tests

- **WHERE**: `tests/e2e/tts.rs` (NEW)
- **HOW** — scenarios:
  1. **Standalone + routing**: text in a Qwen3-TTS-covered language → audio streamed from primary.
  2. **Fallback routing**: text in a non-covered language → audio streamed from fallback.
  3. **Hard error**: unsupported language → explicit error, no audio.
  4. **Language override**: explicit `language` skips detection and forces the tier.
  5. **Cancellation**: long synthesis cancelled mid-stream → delivery stops promptly, `200 cancelled`.
  6. **Voice cloning rejected**: request with a `reference_audio` field → rejected at the API boundary (never reaches the model).
  7. **Conversation-attached**: (deferred to Phase 21 end-to-end) binary frames reach the conversation client-stream.
- **Category**: `deep` | Skills: [`programming`, `debugging`]
- **Verify**: `cargo test --test tts` all pass; `cargo test --workspace` green.

---

## Acceptance Criteria

- [ ] `tts-primary` (Qwen3-TTS, CustomVoice) and `tts-fallback` (Chatterbox) both serve streamed audio; preset mode only.
- [ ] Text LID with explicit `language` override; override skips detection.
- [ ] Routing selects primary/fallback correctly; uncovered language → hard error.
- [ ] Voice preset catalog resolves per-tier; unknown id errors.
- [ ] Standalone delivery streams chunked audio with `tts_request_id` minted on accept.
- [ ] Cancellation stops synthesis + delivery promptly.
- [ ] Conversation-attached delivery frames binary agent-audio into the client-stream (contract + unit-tested; e2e in Phase 21).
- [ ] Voice cloning fully unexposed at the API boundary.
- [ ] E2E suite green; clippy `-D warnings` clean.

## Commit Strategy

Branch: `phase-20-tts-streaming`

Atomic commits:

1. `feat(tts-primary): Qwen3-TTS CustomVoice streaming service via vLLM-Omni`
2. `feat(tts-fallback): Chatterbox-Multilingual V3 standalone streaming service`
3. `feat(tts-gateway): text language detection with override`
4. `feat(tts-gateway): voice preset catalog (per-tier resolution)`
5. `feat(tts-gateway): tiered model routing with hard-error fallback`
6. `feat(tts-gateway): standalone chunked streaming delivery + tts_request_id`
7. `feat(tts-gateway): in-flight cancellation endpoint`
8. `feat(tts-gateway): conversation-attached delivery (binary agent-audio frames)`
9. `test(e2e): TTS streaming suite`
