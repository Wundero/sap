# Unified platform TTS

Streaming TTS is part of the API role. It detects or accepts a language, selects the primary
or fallback model tier, streams audio from the model service, and records requests in
Postgres so cancellation works across API instances.

## Configuration

```toml
[tts]
primary_url = "http://vllm-qwen3-tts:8000"
fallback_url = "http://torch-chatterbox:8001"
default_voice = "default"
```

Environment overrides: `SAP_TTS_PRIMARY_URL`, `SAP_TTS_FALLBACK_URL`,
`SAP_TTS_DEFAULT_VOICE`.

## API

`POST /v1/tts/stream`

```json
{"text": "Hello there", "language": "en", "voice": "default"}
```

Unknown fields are rejected, including any voice-cloning input. The response is `202
Accepted` with `x-tts-request-id` and `audio/wav` streamed as a chunked body. The primary
tier is used when it supports the language and is configured; a failed primary request
falls back when the fallback tier supports the language.

`POST /v1/tts/stream/{request_id}/cancel` marks the request cancelled in Postgres. Cancellation also emits a Postgres `NOTIFY` on `tts_cancel`; a listener in each API process
fans it into a broadcast channel, and active streams select on that channel between audio
chunks. This avoids a database query per chunk while remaining multi-host correct.

## Current limits

- Voice identifiers are passed through to the selected model tier; per-tier preset
  catalogs are not implemented yet.
- Fallback is attempted when opening the upstream stream fails; a stream that fails after
  partial audio has been sent is not retried.
- Conversation-attached delivery is not wired into this endpoint yet.
