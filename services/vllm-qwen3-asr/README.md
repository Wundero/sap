# vllm-qwen3-asr — Qwen3-ASR via vLLM

Model-serving service for Qwen3-ASR (1.7B) using vLLM's serving backend.

## Endpoints

### GET /health
Returns model loading status.

### POST /v1/chat/completions
OpenAI-compatible chat completions endpoint with audio input support.

**Request format:**
```json
{
  "model": "qwen3-asr",
  "messages": [
    {
      "role": "user",
      "content": [
        {"type": "audio", "audio": "<base64-encoded-audio>"},
        {"type": "text", "text": "Transcribe the audio."}
      ]
    }
  ],
  "max_tokens": 1024,
  "temperature": 0.0,
  "logprobs": true,
  "top_logprobs": 5
}
```

**Response format:**
Standard OpenAI chat completion response with `choices[0].message.content` containing transcript
and `choices[0].logprobs` containing per-token log probabilities.

## Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `MODEL_PATH` | `/models/qwen3-asr-1.7b` | Path to Qwen3-ASR model weights |
| `PORT` | `8000` | HTTP server port |

## GPU Requirements

- NVIDIA GPU with CUDA 12.4+
- Minimum 8GB VRAM for 1.7B model
- 16GB+ recommended for 0.6B quantized variant
