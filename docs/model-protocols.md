# Model audio protocols

Model services return versioned resource measurements (`usage`) with every
response; see [model-usage-contract.md](model-usage-contract.md).

## Legacy inline API (retained)

- ONNX ASR services accept `POST /asr` with raw WAV bytes.
- The diarization service accepts `POST /diarize` and `/embed` with any audio format the
  shared decoder supports (including WebM/Opus and ffmpeg-fallback formats), and resamples
  WAV input to 16 kHz mono PCM before diarization or embedding. The 512 MiB body limit
  bounds compressed bytes rather than decoded PCM/`f32` memory; a 3-hour recording still
  needs roughly 1 GB of service heap, so keep the endpoint bearer-protected.
- Primary Qwen3 ASR accepts OpenAI-compatible `/v1/chat/completions` with base64 audio.
- These remain supported; no existing client breaks.

## Bounded window and batch protocol

Workers wrap model transcription in `ChunkedTranscriber` (config
`worker.asr_window_ms` / `SAP_ASR_WINDOW_MS`, default 30000 ms). It incrementally decodes
PCM as the input is fed and uses the earshot VAD to find speech, splitting at diarized
speaker changes when available. Without a caller-supplied language, speech is grouped into
3–10 second detection chunks, encoded as WAV, and sent to the existing inline model
endpoints with bounded requests; completion results are saved per `asr_segment` chunk and
same-language transcript results are merged into utterances up to `window_ms` (30 seconds
by default). Chunk cuts prefer pauses leaving at least 3 seconds, then the quietest 160 ms
window near the limit, then a hard limit with about 2 seconds of overlap whose repeated
words are removed when joining. When the caller supplies `language`, detection chunking is
skipped and segments are built directly up to the configured maximum before transcription.
Timestamps are offset to the original recording, and each utterance carries its language,
confidence, and source. This caps each model request body and avoids buffering the full
decoded PCM. Workers save each segment result with the audio, policy, and model identity
(including speaker-boundary hash) so retries resume from the first missing chunk and old
`asr_window` results are not reused. Issue #133 will add audio language detection over
detection chunks and join same-language PCM into segments up to the maximum before ASR.

The scheduler (`worker.asr_batch_size` / `SAP_ASR_BATCH_SIZE`, default 4, maximum 64;
`worker.asr_batch_wait_ms` / `SAP_ASR_BATCH_WAIT_MS`, default 20, `0` dispatches
immediately; `worker.asr_max_parallel_segments` / `SAP_ASR_MAX_PARALLEL_SEGMENTS`,
default 8) mixes clips from concurrent recordings, groups identical policies and similar
clip lengths, and round-robins per recording and across policy/length groups so a busy
recording or bucket cannot starve waiting work. Workers set an internal
`tenant:app` isolation key on the policy, which partitions batches so even identical
policies from different tenants never share a model batch. Queued audio is bounded
(`max_queued_bytes`, default 32 MiB), each recording keeps at most
`max_parallel_segments` clips and bounded encoded bytes in flight, and PCM is dropped
after encoding each window. Results are reordered by segment index and saved individually
with the audio, policy, and model identity so retries skip finished windows; a failed clip
fails only its own slot. Batches that report out-of-memory reduce the learned batch limit,
re-split queued chunks, retry only the failed clips, and gradually recover the limit after
full successful batches; a model panic fails only its batch's callers instead of hanging
queued work. Per-clip errors stay in their recording's result.

The streaming decoder uses bounded input/output channels (capacity 2) and a bounded PCM
buffer; finish is streamed into the windower chunk by chunk. Callers that push without
draining receive a backpressure error after the bounded buffer fills instead of unbounded
growth. The GPU supervisor splits child requests under the 128 MiB frame cap using the
base64+policy size estimate, returning a per-clip error for a single oversized clip, so
large configured batches cannot repeatedly crash the child.

The GPU child forwards each batch through `Engine::transcribe_batch` (with the request
cancel handle); `transcribe-cpp` uses `run_batch` for supported loaded architectures.
Qwen and Parakeet batch encoder/prefill and decode; Cohere and Whisper 0.6.0 batch only
the decoder while the encoder stays serial per utterance/clip, so their gains are
decoder-only. Unknown architectures run clips serially inside the child. Per-clip
truncation/repetition partials map through the same shared `map_transcribe_result` path
as single clips, returning a finished transcript with warning instead of failing the job.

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

## Live streaming protocol

Live speech models expose a WebSocket endpoint (for example `onnx-parakeet`'s `/stream`
when `PARAKEET_STREAM_MODEL_PATH` is configured with a streaming FastConformer-TDT
transducer; `PARAKEET_STREAM_MODEL_TYPE` defaults to `nemo_transducer`). The server holds
one independent stateful decoder stream per WebSocket connection.

- Client -> model: binary WebSocket frames containing raw 16 kHz mono signed 16-bit
  little-endian PCM. Each chunk is processed in order without resetting model state.
- Client -> model: `{"type":"finish"}` flushes the final audio and closes the stream.
- Model -> client: zero or more JSON events followed by exactly one
  `{"type":"ack"}` per binary chunk or finish message:
  - `{"type":"partial","text":"..."}` — cumulative text for the current turn (replaces
    the previous partial).
  - `{"type":"final","text":"...","language":"en"}` — final text for the turn.
  - `{"type":"turn_end"}` — turn boundary; the next partial starts a new turn.
  - `{"type":"error","message":"..."}` — stream failure, then the connection closes.
- `X-Language` on the WebSocket handshake carries the selected language hint; models
  configured with `SAP_INTERNAL_TOKEN` also require `Authorization: Bearer <token>`.
- The handshake is an internal model-service connection; `/health` stays open.

The server router (`LiveModelRouter`) sends each track to its configured per-language
fast model URL when the session policy or detected transcript language matches, and uses
the configured multilingual fallback otherwise. A failed fast-model connection retries
with the fallback. Live model URLs are configured separately from worker final-pass ASR
models so a non-streaming Whisper model is never selected for live streaming by accident;
when no live model is configured, live provisional transcription uses the legacy
`SAP_ASR_*` request/response fallback instead.

## Live decoder path

Non-live decoding and model-window preparation use Symphonia (including the pure-Rust
Opus decoder) plus Rubato resampling, falling back to ffmpeg on decode errors. Live
streaming connections use one persistent ffmpeg process per session for incremental
container decoding; the resulting PCM is consumed as bounded uncommitted windows and the
encoded stream is spooled to a temporary file rather than held in memory.
