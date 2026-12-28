# vllm-qwen3-asr — Qwen3-ASR service

Qwen3-ASR (1.7B) served through the native `transformers` implementation using the
official `Qwen/Qwen3-ASR-1.7B-hf` checkpoint. The service directory name is retained for
compatibility with existing deployment config. It requires an NVIDIA GPU with CUDA.

## Endpoints

### GET /health

Returns `{"status":"ok"}` after model loading completes.

### POST /v1/chat/completions

Accepts the speech-platform chat-completions request. Audio is base64-encoded 16-bit PCM
WAV in a content item with `"type": "audio"`. An optional text item
`"The language is en."` forces a language; every language Qwen3-ASR supports is accepted
by ISO code or name (Arabic, Cantonese, Chinese/Mandarin, Czech, Danish, Dutch, English,
Filipino/Tagalog, Finnish, French, German, Greek, Hindi, Hungarian, Indonesian, Italian,
Japanese, Korean, Macedonian, Malay, Persian, Polish, Portuguese, Romanian, Russian,
Spanish, Swedish, Thai, Turkish, Vietnamese), with optional region suffixes such as
`pt-BR` or `zh-CN`. Omitting the language hint uses automatic detection. An unknown
language hint returns HTTP 400 instead of being silently treated as auto-detect.

The response contains the recognized text at `choices[0].message.content`, generated
token log-probabilities in `choices[0].logprobs`, and the detected or requested language
code at top-level `language` (`null` when unknown). The Rust client groups those tokens
into words and uses the average token confidence for each word.

## Environment Variables

| Variable | Default | Description |
|---|---|---|
| `MODEL_PATH` | `/models/qwen3-asr-1.7b` | Path to the downloaded model directory |
| `PORT` | `8000` | HTTP port inside the container |

## Local setup

Download the pinned weights with `scripts/fetch-models.sh`, then start the ASR profile:

```bash
docker compose -f docker/platform-compose.yml --profile asr up -d --build \
  vllm-qwen3-asr onnx-whisper onnx-parakeet
```

The service is published as `http://localhost:8085` by the compose file.
