# Conversations and voice agent

A conversation wraps a live session with durable turn state, an optional wake phrase, and
spoken replies.

## Configuration

```toml
[agent]
llm_url = "http://llm:8000"
model = "default"
# api_key = "..."
system_prompt = "You are a concise, helpful voice assistant."
```

The LLM endpoint must implement OpenAI-compatible `POST /v1/chat/completions` with a
non-streaming response. Environment overrides: `SAP_LLM_URL`, `SAP_LLM_MODEL`,
`SAP_LLM_API_KEY`, `SAP_LLM_SYSTEM_PROMPT`.

## HTTP

`POST /v1/conversations` creates a server-mode session and conversation:

```json
{"voice": "default", "language": "en", "wake_phrases": ["hey assistant"],
 "end_of_thought_silence_ms": 1000}
```

`POST /v1/conversations/{id}/turns` accepts `{"text": "..."}` and returns the stored turn
ID, assistant reply, and a URL that streams the spoken reply.

`POST /v1/conversations/{id}/turns/{turn_id}/audio` streams TTS audio for that turn.

`POST /v1/conversations/{id}/stop` stops the conversation. `GET
/v1/conversations/{id}` returns state and configuration.

## WebSocket voice path

Connect to `GET /v1/conversations/{id}/stream` and send the same sequenced binary audio
frames as a session stream. Text messages `{"type":"stop"}` stop the conversation.

- When wake phrases are configured the conversation starts inactive. Wake matching uses
  normalized edit distance against each configured phrase with `wake_phrase_tolerance`
  (default `0.3`), so minor ASR spelling differences match without substring-only matching.
- Provisional transcripts are sent as `transcript` events and are produced incrementally
  by the session live processor.
- Turn-taking waits for transcript stability (300 ms) plus a completion cue (terminal
  punctuation or a non-continuation final word). `end_of_thought_silence_ms` is only the
  maximum-wait fallback, not the sole detector. The LLM reply is sent as `assistant_text`,
  TTS starts (`tts_start`), and synthesized audio is sent as binary WebSocket messages
  followed by `tts_end`.
- Audio arriving while TTS is streaming triggers `barge_in`, cancels the TTS request in
  Postgres, and is processed as new user audio.

## Current limits

- The default wake backend uses text edit-distance over custom phrases. Setting
  `wake_backend = "acoustic"` uses a dedicated sherpa-onnx streaming keyword-spotting
  model (`SAP_WAKE_MODEL_PATH`) when the server is built with the `acoustic-wake` feature;
  otherwise it falls back to text matching.
- Completion cues are lightweight linguistic heuristics rather than a learned semantic
  endpointing model; the maximum-silence fallback still guarantees turn completion.
- Only one client stream is provided; the legacy separate admin stream is not ported.
- Turns use the current provisional transcript since the previous turn; overlap and
  correction against the final session transcript are not handled.
- LLM responses use SSE streaming and sentence-boundary accumulation; completed sentences
  are sent to TTS while later sentences are still generating.
