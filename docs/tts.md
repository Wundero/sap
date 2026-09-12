# TTS Streaming Gateway

Streaming text-to-speech with tiered model routing, language detection, a preset
voice catalog, standalone and conversation-attached delivery, and in-flight
cancellation. The gateway is implemented in `services/tts-gateway/`; the two model
serving services are `services/tts-primary/` (Qwen3-TTS via vLLM-Omni) and
`services/tts-fallback/` (Chatterbox-Multilingual V3).

## Routes

| Method | Path | Behavior |
|---|---|---|
| `GET` | `/health` | Liveness probe, `200 {"status":"ok"}`. |
| `POST` | `/v1/tts/stream` | Synthesize text to streamed audio (or relay to a conversation). |
| `POST` | `/v1/tts/stream/{tts_request_id}/cancel` | Cancel an in-flight synthesis. |

### `POST /v1/tts/stream`

Request body (unknown fields are rejected at the boundary via
`#[serde(deny_unknown_fields)]`):

- `text` (required string): text to synthesize. Empty/whitespace returns `400`.
- `language` (optional string): explicit language override; skips detection.
- `voice` (required string): preset voice id.
- `conversation_id` (optional string): switches to conversation-attached delivery.

Unknown fields, notably `reference_audio`, are rejected with `422` before any model
call.

Two delivery shapes:

**Standalone** (no `conversation_id`): returns `202 Accepted` with
`Content-Type: audio/wav`, an `x-tts-request-id: <uuid>` header, and the synthesized
audio as the chunked response body. The request id arrives immediately in the status
line and headers while the body streams audio.

**Conversation-attached** (`conversation_id` present): returns `202` JSON
`{"tts_request_id":"<uuid>"}` and delivers audio out-of-band to the Redis pub/sub
channel `conversation:{id}:agent_audio`. Requires Redis; when Redis is unavailable
this returns `503`.

Errors map as follows: `400` for bad input (empty text, unknown voice, unsupported
language), `404` for unknown cancel target, `502` for upstream synthesis failure, and
`503` when a delivery dependency is unavailable.

### `POST /v1/tts/stream/{tts_request_id}/cancel`

Returns `200 {"status":"cancelled"}` when the request is in flight and cancelled, or
`404 {"error":"unknown tts_request_id: ..."}` when the id is unknown or already
removed.

## Language detection and override

Detection (`lid.rs`) is self-contained (no external crates, no network):

1. **Script detection** for non-Latin text: CJK → `zh`, kana → `ja`, Hangul → `ko`,
   Arabic → `ar`, Hebrew → `he`, Greek → `el`, Cyrillic → `ru`, Devanagari → `hi`.
   The dominant script wins.
2. **Latin stopword scoring** over compact per-language stopword sets for
   `en, es, fr, de, pt, it, nl, pl, sv, no, da, fi, tr, ms, sw`. The best-scoring
   language wins.

`normalize_language` lowercases, normalizes underscores to hyphens, and strips the
region subtag, but preserves finetune tags in full: `pt-br`, `es-es`, `pt-pt`,
`zh-cmn`, `es-mx-latam`.

An explicit `language` override wins over detection entirely (its value is normalized
and used directly). An empty override falls back to detection. If neither produces a
language, the request fails with `400 "could not determine language"`.

## Tiered routing

`route.rs` selects the model tier, normalizing the language and matching on its
primary subtag:

- **Primary** (Qwen3-TTS CustomVoice): `en, zh, ja, ko, de, fr, ru, pt, es, it`.
- **Fallback** (Chatterbox): `ar, da, de, el, en, es, fi, fr, he, hi, it, ja, ko, ms,
  nl, no, pl, pt, ru, sv, sw, tr, zh`.

Primary wins on overlap. A language covered by neither tier returns a hard
`400 "language not supported by either configured model: {lang}"`.

This coverage set is a documented placeholder to confirm against real model
capabilities, not a validated capability matrix.

The gateway requests upstream synthesis with `response_format: "wav"` and
`stream: true` always, mapping the tier to the primary or fallback service's
`POST /v1/audio/speech`.

## Voice preset catalog

`voices.toml` holds a list of `[[voices]]` entries, each with `id`, `primary`, and
`fallback` preset names. The shipped catalog:

| id | primary | fallback |
|---|---|---|
| `agent-default` | `aiden` | `chatterbox-neutral` |
| `agent-warm` | `serena` | `chatterbox-warm` |
| `agent-calm` | `dylan` | `chatterbox-calm` |

Resolution picks the preset name for the selected tier. A missing catalog file falls
back to the built-in placeholder (the same three voices). An unknown voice id returns
`400 "unknown voice id: {id}"`.

The catalog is loaded from `TTS_VOICES_PATH` (default `voices.toml`), mounted in
Docker as `/etc/sap/voices.toml`.

## Delivery and cancellation

- **Standalone** delivery wraps the upstream byte stream in a cancellable body that
  observes the cancellation watch channel and ends the body as soon as cancellation
  fires. The registry entry is removed on completion or drop.
- **Conversation-attached** delivery spawns a task that forwards upstream chunks to
  the Redis agent-audio channel, stopping when the stream ends or cancellation fires,
  then removes the registry entry.

Cancellation is in-process: the registry is a `watch` channel map keyed by
`tts_request_id`, not Redis-backed. Consequence: auto-cancel only works when the
cancel request lands on the same replica as the in-flight synthesis. Current Swarm
replicas for `tts-gateway` is `1`, so this holds today, but would break with more than
one replica.

## Python model services

Both `tts-primary/serve.py` and `tts-fallback/serve.py` expose `GET /health` and
`POST /v1/audio/speech` with an OpenAI-compatible request shape. The gateway always
requests `response_format=wav` and `stream=true`.

- `tts-primary` (Qwen3-TTS): rejects `response_format=opus` with `400`; always emits a
  WAV container (RIFF/WAVE header + 16-bit mono PCM chunks).
- `tts-fallback` (Chatterbox): accepts `wav`/`ogg` for interface parity but still
  emits a WAV container. Its `checkpoint_for` single-language finetune selection is
  implemented but not wired into the request path.

## No voice cloning

Voice cloning is an explicit non-goal. The service supports preset voices only.

Unknown fields (notably `reference_audio`, which would enable the Base/cloning path)
are rejected at the boundary before any model call:

- Gateway: `#[serde(deny_unknown_fields)]` on `TtsStreamRequest` → `422`.
- `tts-primary` and `tts-fallback`: Pydantic `ConfigDict(extra="forbid")` on their
  request models → `422`.

A cloning request never reaches a model.

## Related specifications

- [prds/tts-streaming-prd.md](../prds/tts-streaming-prd.md): streaming TTS PRD.
- [plans/20-tts-streaming.md](../plans/20-tts-streaming.md): TTS streaming implementation plan.
