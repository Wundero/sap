# torch-chatterbox — Chatterbox-Multilingual V3

Model-serving service for Chatterbox-Multilingual V3 in its own standalone
container (not vLLM-Omni). Exposes the exact same text-in → streamed-audio-out
HTTP interface as `vllm-qwen3-tts` (Qwen3-TTS), so the gateway's tier routing is
a single branch.

**Preset-voice mode only.** Voice cloning is explicitly out of scope
(PRD §2): no `reference_audio` parameter, no "Base" mode. Requests carrying a
`reference_audio` (or any unknown) field are rejected at the API boundary
with 422 and never reach the model.

## Endpoints

### GET /health

Returns model loading status. Independent of the model — always 200.

```json
{"status": "ok", "model_loaded": false}
```

### POST /v1/audio/speech

Text in, streamed audio out. Weights are loaded offline from `MODEL_PATH` /
`FINETUNE_PATH` through `ChatterboxMultilingualTTS.from_local` (never downloaded
at runtime). Chatterbox's `generate()` returns a complete waveform tensor;
the service converts it to 16-bit mono PCM and streams it in ~50 ms chunks
(not token-incremental synthesis). Response body: 44-byte RIFF/WAVE header
followed by 16-bit PCM chunks (`Content-Type: audio/wav`; `audio/ogg` for
`response_format="ogg"`).

**Request format:**

```json
{
  "model": "chatterbox",
  "input": "Bienvenido a bordo.",
  "voice": "agent-1",
  "language": "es-mx-latam",
  "response_format": "wav",
  "stream": false
}
```

| Field | Type | Default | Notes |
|---|---|---|---|
| `model` | str | `"chatterbox"` | Fixed. |
| `input` | str | required | Text to synthesize. Empty → 400. |
| `voice` | str | required | Preset agent voice id. |
| `language` | str \| null | null | Optional language hint (see finetune preference). |
| `response_format` | str | `"wav"` | `"wav"` or `"ogg"`. |
| `stream` | bool | false | Accepted for parity with vllm-qwen3-tts; output is always streamed. |

Errors: 400 empty input / bad `response_format`, 422 unknown field
(including `reference_audio`), 503 model not loaded.

## Finetune preference

Chatterbox-Multilingual V3 ships a general multilingual checkpoint plus
dedicated single-language finetunes. `checkpoint_for(language)` maps a language
to its preferred finetune; the service selects that finetune when its directory
is staged under `FINETUNE_PATH`, otherwise it falls back to the general
checkpoint (PRD §4.2):

| Incoming language | Normalized | Checkpoint |
|---|---|---|
| `zh-cmn`, `zh-cn`, `zh`, `cmn` | `zh-cmn` | `$FINETUNE_PATH/zh-cmn` |
| `es-mx-latam`, `es-mx`, `es-419` | `es-mx-latam` | `$FINETUNE_PATH/es-mx-latam` |
| `pt-br` | `pt-br` | `$FINETUNE_PATH/pt-br` |
| `es-es` | `es-es` | `$FINETUNE_PATH/es-es` |
| `pt-pt` | `pt-pt` | `$FINETUNE_PATH/pt-pt` |
| `hi` | `hi` | `$FINETUNE_PATH/hi` |
| anything else (e.g. `ar`, `tr`, `None`) | — | `$MODEL_PATH` (general) |

## Supported languages

Arabic, Danish, German, Greek, English, Spanish, Finnish, French, Hebrew,
Hindi, Italian, Japanese, Korean, Malay, Dutch, Norwegian, Polish,
Portuguese, Russian, Swedish, Swahili, Turkish, Chinese — plus the
single-language finetunes above. Exposed as `SUPPORTED_LANGUAGES` in
`serve.py` for documentation; routing lives in the gateway, not here.

## Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `MODEL_PATH` | `/models/chatterbox-multilingual-v3` | General multilingual checkpoint weights |
| `FINETUNE_PATH` | `/models/chatterbox-finetunes` | Root of the single-language finetunes |
| `PORT` | `8000` | HTTP server port |

## Model weights

The multilingual checkpoint files come from the public `ResembleAI/chatterbox` repository
(`ve.pt`, `t3_mtl23ls_v2.safetensors`, `s3gen.pt`, `grapheme_mtl_merged_expanded_v1.json`,
`conds.pt`, and `Cangjie5_TC.json`). Stage them under `MODEL_PATH`; the service runs with
`HF_HUB_OFFLINE=1` and never downloads weights at request time. `Cangjie5_TC.json` is read
directly from the flat checkpoint directory (or `MODEL_PATH` for finetunes) instead of the
Hugging Face cache, so Chinese tokenization works offline. Language finetunes such as
`ResembleAI/Chatterbox-Multilingual-zh-cmn` can be staged under `FINETUNE_PATH/<key>`.

## GPU Requirements

- NVIDIA GPU with CUDA 12.4+
- 8GB+ VRAM recommended (model loads lazily on first request)
