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
language hint returns HTTP 400 instead of being silently treated as auto-detect. Other
text items (the scene-setting prompt, `Use these key terms for guidance:` guidance, and
draft hints) are joined into the model's free-form `context` (capped at 4096 characters)
for contextual biasing. Prompt, keyterms, and hints are never logged.

The response contains the recognized text at `choices[0].message.content`, generated
token log-probabilities in `choices[0].logprobs`, and the detected or requested language
code at top-level `language` (`null` when unknown). The Rust client groups those tokens
into words and uses the average token confidence for each word.

### POST /v1/align

Forced word/character alignment for estimated Qwen transcript timings. Request JSON carries
base64 16-bit PCM WAV audio, a language code from the aligner's supported set, and the
transcript text:

```json
{"audio":"<base64 wav>","language":"es","text":"hola mundo"}
```

Response: `{"language":"es","words":[{"text":"hola","start_ms":120,"end_ms":340}]}`.
Supported aligner languages: Chinese (`zh`), English (`en`), Cantonese (`yue`), French
(`fr`), German (`de`), Italian (`it`), Japanese (`ja`), Korean (`ko`), Portuguese (`pt`),
Russian (`ru`), and Spanish (`es`). Unsupported languages and clips longer than 300 seconds
return HTTP 400; empty text returns an empty word list. Errors never echo transcript/audio
content. The aligner checkpoint is loaded lazily from the local path only
(`local_files_only=True`, `trust_remote_code=False`) and `transformers` is pinned to the
version in `uv.lock`; no untrusted remote code is downloaded.

The aligner section of `scripts/fetch-models.sh` pins
`Qwen/Qwen3-ForcedAligner-0.6B-hf` at revision
`c07281df297b9905d24a508279258cccf987a064` (licence Apache-2.0) and verifies each file's
SHA-256. The main weight is `model.safetensors`, SHA-256
`00568245ceca5af1991d28562a75fe1ddc9bfeb041c27fda66947ea05c47fb86`, 1,835,545,960 bytes.
Timing accuracy, latency, and GPU memory have not been measured in this repository.

## Environment Variables

| Variable | Default | Description |
|---|---|---|
| `MODEL_PATH` | `/models/qwen3-asr-1.7b` | Path to the downloaded ASR model directory |
| `ALIGNER_MODEL_PATH` | `/models/qwen3-forced-aligner-0.6b` | Path to the pinned local forced-aligner directory |
| `PORT` | `8000` | HTTP port inside the container |

## Local setup

Download the pinned weights with `scripts/fetch-models.sh`, then start the ASR profile:

```bash
docker compose -f docker/platform-compose.yml --profile asr up -d --build \
  vllm-qwen3-asr onnx-whisper onnx-parakeet
```

The service is published as `http://localhost:8085` by the compose file.

Run the opt-in real-weight keyterm check (skipped by default) against downloaded weights:

```bash
SAP_QWEN3_ASR_MODEL_PATH=/models/qwen3-asr-1.7b uv run --extra model pytest tests/test_real_weights.py
```
