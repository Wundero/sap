# Model audio protocols

## Legacy inline API (retained)

- ONNX ASR services accept `POST /asr` with raw WAV bytes.
- Primary Qwen3 ASR accepts OpenAI-compatible `/v1/chat/completions` with base64 audio.
- These remain supported; no existing client breaks.

## Bounded window protocol

Workers wrap model transcription in `ChunkedTranscriber` (config
`worker.asr_window_ms` / `SAP_ASR_WINDOW_MS`, default 30000 ms). The worker decodes PCM
once, splits it into bounded windows, encodes each as WAV, calls the existing inline model
endpoints with only that window, offsets timestamps, and merges utterances. This caps each
model request body and works with all existing model services.

## Storage-source protocol

The ONNX ASR services expose `POST /asr/source`:

```json
{"url":"https://storage.example/audio.wav","start_byte":0,"end_byte":1048575,"language":"en"}
```

The model service fetches the URL (using an HTTP `Range` header when byte bounds are
given), decodes only that response, and returns the same response schema as `/asr`. This
lets callers provide a storage URL/range instead of transferring full audio through the
worker. Legacy `/asr` remains available.

## Live decoder path

Non-live decoding and model-window preparation use Symphonia (including the pure-Rust
Opus decoder) plus Rubato resampling, falling back to ffmpeg on decode errors. Live
streaming connections use one persistent ffmpeg process per session for incremental
container decoding; the resulting PCM is consumed as bounded uncommitted windows and the
encoded stream is spooled to a temporary file rather than held in memory.
