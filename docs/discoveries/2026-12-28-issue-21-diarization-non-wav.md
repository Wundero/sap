# Diarization non-WAV audio support (issue #21)

- **Root cause of WebM failures**: `ProcessingPipeline` and `HttpDiarizer` forwarded the
  original encoded bytes unchanged, while `onnx-diarization`'s `/diarize` and `/embed`
  handlers used `hound` WAV decoding only. The service now uses `sap-processing`'s shared
  `decode_pcm16k` decoder (Symphonia/Opus + Rubato, ffmpeg fallback), which also resamples
  48 kHz WAV to 16 kHz mono PCM before the 16 kHz sherpa-onnx diarizer and embedder, fixing
  previously compressed turn times.
- **One source decode per job**: `ProcessingPipeline` decodes to canonical 16 kHz mono WAV
  once and passes the same `AudioInput` to ASR and diarization. When speaker matching is
  configured, the worker decodes first and passes that WAV through the pipeline and
  `match_speakers`. Canonical 16 kHz mono PCM16 WAV has a header-only fast path in
  `decode_to_wav` (returned borrowed via `Cow` so already-decoded worker/pipeline input is
  not copied) and a direct sample path in `decode_pcm16k`, avoiding repeat codec
  decoding/resampling; `ChunkedTranscriber` still streams WAV in bounded windows. Peak
  worker memory is therefore roughly two decoded-WAV buffers per job (~700 MB for a 3-hour
  16 kHz mono session): the shared canonical WAV plus the transient `/diarize` request body
  or `match_speakers` PCM copy. Combined with the diarization service's ~1 GB heap per large
  request, long sessions still need that headroom until streaming end-to-end is added.
- **Speaker matching now uses the shared decoder**: `match_speakers` previously used
  `hound` directly and silently skipped any non-WAV input. It now calls `decode_pcm16k`
  (16 kHz fixed sample rate) and encodes clips with `pcm16k_to_wav`; the test fixture
  `crates/sap-processing/tests/fixtures/tone.webm` is a generated 0.5 s Opus/WebM tone,
  keeping tests independent of a runtime ffmpeg binary.
- **Session format**: Sessions default to `audio/webm`, so the worker path that decodes once
  before the pipeline/embedder also covers assembled session final audio; the separate
  `source_url` shortcut remains disabled whenever an embedder or diarizer needs local
  audio.
