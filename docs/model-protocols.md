# Model audio protocols

## Legacy inline API (retained)

- ONNX ASR services accept `POST /asr` with raw WAV bytes.
- The diarization service accepts `POST /diarize` and `/embed` with any audio format the
  shared decoder supports (including WebM/Opus and ffmpeg-fallback formats), and resamples
  WAV input to 16 kHz mono PCM before diarization or embedding. The 512 MiB body limit
  bounds compressed bytes rather than decoded PCM/`f32` memory; a 3-hour recording still
  needs roughly 1 GB of service heap, so keep the endpoint bearer-protected.
- Primary Qwen3 ASR accepts OpenAI-compatible `/v1/chat/completions` with base64 audio.
- These remain supported; no existing client breaks.

## Bounded window protocol

Workers wrap model transcription in `ChunkedTranscriber` (config
`worker.asr_window_ms` / `SAP_ASR_WINDOW_MS`, default 30000 ms). It incrementally decodes
PCM as the input is fed, uses the earshot VAD to move a window boundary into a nearby
silence gap when possible, encodes each bounded window as WAV, calls the existing inline
model endpoints with only that window, offsets timestamps, and merges utterances. This caps
each model request body, avoids cutting speech at fixed 30-second boundaries where silence
exists, and avoids buffering the full decoded PCM. Workers save each window result with the
audio, policy, and model identity so retries resume from the first missing window.

## Storage-source protocol

The ONNX ASR services expose `POST /asr/source`:

```json
{"url":"https://storage.example/audio.wav","start_byte":0,"end_byte":1048575,"language":"en"}
```

The model service fetches the URL (using an HTTP `Range` header when byte bounds are
given), decodes only that response, and returns the same response schema as `/asr`. This
lets callers provide a storage URL/range instead of transferring full audio through the
worker. Legacy `/asr` remains available.

Workers automatically select this protocol when the destination exposes a signed GET URL
(S3-compatible destinations), every configured ASR model supports storage sources, and no
diarizer/embedding comparison requires local bytes. Otherwise workers use bounded inline
windows.

## Live decoder path

Non-live decoding and model-window preparation use Symphonia (including the pure-Rust
Opus decoder) plus Rubato resampling, falling back to ffmpeg on decode errors. Live
streaming connections use one persistent ffmpeg process per session for incremental
container decoding; the resulting PCM is consumed as bounded uncommitted windows and the
encoded stream is spooled to a temporary file rather than held in memory.
