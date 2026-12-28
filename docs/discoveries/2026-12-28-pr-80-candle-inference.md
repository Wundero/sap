# Discoveries — PR #80: feat(models): add in-process Candle ASR backend

## In-process Candle inference tier (issue #48)

- **Design amendment**: in-process Rust inference (`native`, primarily Candle, and
  `onnx`) is an allowed execution tier under the #34 registry/backend contracts beside
  separate HTTP `sidecar` services; pipelines may mix tiers per immutable model version.
- **Candle Qwen3-ASR feasibility**: `candle-transformers` 0.11.1 has Whisper and Qwen3
  text models but no `qwen3_asr` audio encoder/conditional-generation class. The pinned
  Qwen3-ASR-1.7B config is `Qwen3ASRForConditionalGeneration` with a 24-layer 128-mel
  audio encoder and Qwen3 thinker; a port needs the audio encoder/projector, multimodal
  embedding assembly/logprobs, and parity evaluation. Qwen3-ASR stays sidecar-only for
  now; Whisper is the first native ASR backend.
- **Native Whisper backend**: new `sap-candle` crate implements `BackendFactory` for
  `BackendKind::Native`, loading Candle Whisper (safetensors + tokenizer + mel filters)
  from a safely extracted verified weight tar or directory. It maps decoded segments to
  canonical transcripts with approximate word timings and supports `cuda`/`metal`
  features plus `SAP_CANDLE_DEVICE`. Workspace `unsafe_code = deny` is preserved by using
  Candle's buffered safetensors `VarBuilder` instead of mmap.
- **Whisper timing units**: Candle's `seek`/segment lengths are mel frames at 100
  frames/s (`SAMPLE_RATE / HOP_LENGTH`), not samples, so timestamps must use
  `frames * 1000 / 100`; final short windows are padded to Whisper's 3000-frame window
  and language detection uses the 3000-frame mel window rather than the encoder's
  1500-frame positional length.
- **any_tts evaluation**: `any-tts` 0.2.0 is a real Candle TTS crate with a native
  `ModelType::Qwen3Tts` backend for `Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice`, local path
  and in-memory asset-bundle loading, and optional feature selection. It needs both the
  model and speech-tokenizer assets and currently exposes mostly whole-utterance
  synthesis; integrating streaming under #34 and GPU validation remain follow-up work.
- **Failure isolation**: `FaultIsolatedTranscriber` runs model calls in a spawned task
  under a semaphore with a queue timeout and converts panics/task failures into
  `TranscribeError`; Candle inference additionally runs in `spawn_blocking` with
  `catch_unwind`, and a poisoned Whisper engine reloads its runtime from the cached
  assets on the next call. Weight path propagation to factory `BackendOptions` now lets
  any in-process backend consume verified cached artifacts. Only API-only processes
  (`config.api && !config.worker`) log a model pipeline load failure and keep serving;
  combined API+worker and worker-only processes fail fast at startup. Abort builds/GPU
  driver faults remain process-level and require a worker/sidecar tier.
- **Benchmark hooks**: `sap-processing::benchmark_transcriber` measures per-request
  latency, mean/p95, wall time, success counts, and `/proc/self/status` VmHWM peak RSS
  for any transcriber at a chosen concurrency; real-weight accuracy/speed/GPU numbers
  are unverified in this change because no model weights or GPU were available.
