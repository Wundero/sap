# vllm-qwen3-tts — Qwen3-TTS via vLLM-Omni

Model-serving service for Qwen3-TTS (1.7B) using vLLM-Omni's serving backend.
CustomVoice (preset speaker) mode only — voice cloning is not supported.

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
  "voice": "qwen3-tts-xiaoqi",
  "language": "en",
  "response_format": "wav",
  "stream": false
}
```

**Response format:**
Streamed audio bytes. `response_format=wav` → `audio/wav` (RIFF/WAVE header + PCM
chunks); `response_format=opus` → `audio/ogg`. Opus output is currently rejected
with HTTP 400 — route opus requests to torch-chatterbox.

## Voice policy

CustomVoice (preset speakers) only. Select a preset speaker via the `voice`
field. The model's Base/cloning path (`reference_audio`) is intentionally not
implemented: requests containing unknown fields — including `reference_audio` —
are rejected with HTTP 422 before any model call.

## Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `MODEL_PATH` | `/models/qwen3-tts-1.7b` | Path to Qwen3-TTS model weights (volume-mounted, not baked into the image) |
| `PORT` | `8000` | HTTP server port |

## GPU Requirements

- NVIDIA GPU with CUDA 12.4+
- Minimum 8GB VRAM for the 1.7B model
- 16GB+ recommended for full fp16 quality
