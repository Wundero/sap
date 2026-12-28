# vllm-qwen3-tts — Qwen3-TTS via vLLM-Omni

Model-serving service for Qwen3-TTS (1.7B) using vLLM-Omni's serving backend.
CustomVoice (preset speaker) mode only — voice cloning is not supported.

The runtime pair is pinned to `vllm==0.34.0` and `vllm-omni==0.34.0`.
vLLM-Omni is built against the same vLLM major.minor release; mismatched pairs
fail at import time (for example `supports_xccl` imports). Bump both pins
together and rerun the runtime smoke test after changing either one.

## Endpoints

### GET /health
Returns model loading status. Never requires the model to be loaded.

### POST /v1/audio/speech
OpenAI-compatible speech synthesis endpoint. Always returns streamed (chunked) audio.

**Request format:**
```json
{
  "model": "qwen3-tts",
  "input": "Hello, world!",
  "voice": "vivian",
  "language": "en",
  "response_format": "wav",
  "stream": false
}
```

`language` accepts gateway ISO codes (`en`, `zh`, `ja`, `ko`, `de`, `fr`, `ru`,
`pt`, `es`, `it`, with optional region subtags) or Qwen language names; unknown
values fall back to `Auto`. The gateway's generic `voice: "default"` maps to
`DEFAULT_VOICE` (`vivian` by default). Other voices are passed through to the
CustomVoice preset speaker list (`serena`, `vivian`, `uncle_fu`, `ryan`, `aiden`,
`ono_anna`, `sohee`, `eric`, `dylan`).

**Response format:**
Streamed audio bytes. `response_format=wav` → `audio/wav` (RIFF/WAVE header + PCM
chunks); `response_format=opus` → `audio/ogg`. Opus output is currently rejected
with HTTP 400 — route opus requests to torch-chatterbox.

## Voice policy

CustomVoice (preset speakers) only. Select a preset speaker via the `voice`
field. The model's Base/cloning path (`reference_audio`) is intentionally not
implemented: requests containing unknown fields — including `reference_audio` —
are rejected with HTTP 422 before any model call.

## Model weights

Use the CustomVoice checkpoint, not the Base or VoiceDesign variants:

```bash
hf download Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice --local-dir /models/qwen3-tts-1.7b
```

## Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `MODEL_PATH` | `/models/qwen3-tts-1.7b` | Path to Qwen3-TTS CustomVoice weights (volume-mounted, not baked into the image) |
| `DEFAULT_VOICE` | `vivian` | Speaker used when a request sends `voice: "default"` |
| `PORT` | `8000` | HTTP server port |

## GPU Requirements

- NVIDIA GPU with CUDA 12.4+ (driver supporting the bundled PyTorch CUDA runtime)
- Minimum 8GB VRAM for the 1.7B model
- 16GB+ recommended for full fp16 quality

## Tests

```bash
uv sync && uv run pytest                 # unit tests, no model extra required
uv sync --extra model && uv run pytest   # includes real vLLM/vLLM-Omni runtime import
```

The `model` extra installs the pinned runtime; `tests/test_runtime_smoke.py`
imports the real runtime and validates that the vLLM and vLLM-Omni versions
match. CI runs this smoke test with the `model` extra installed, and the
Dockerfile also runs the import check during image builds.
