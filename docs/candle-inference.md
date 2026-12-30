# In-process Candle inference

The unified platform now allows in-process inference as an execution tier beside HTTP
model services. Both tiers implement the same model-registry and stage contracts from
issue #34 (`BackendFactory` / `AsrStage` / `Transcriber`), so a pipeline can select
`backend = "native"` or `backend = "sidecar"` per immutable model version and may mix
them.

## Implemented tier

`crates/sap-candle` provides the `native` backend factory using Candle 0.11.1:

- Architecture `whisper` (Whisper model directory packaged as a tar archive or an
  unpacked directory) on CPU, or CUDA/Metal when built with the optional `sap-candle` `cuda`/`metal`
  features (`cargo build -p sap-server --features sap-candle/cuda` or
  `--features sap-candle/metal`).
- The model manifest must declare `architecture = "whisper"`, `backend = "native"`,
  and `stages = ["asr"]`.
- The weight artifact is a tar archive containing `config.json`, `tokenizer.json`, and
  `model.safetensors`. Extraction rejects absolute paths, `..` components, symlinks, and
  other non-regular entries, and caches the unpacked directory next to the verified
  archive.
- Audio is decoded through the shared Symphonia/ffmpeg decoder to 16 kHz mono PCM, mel
  filters match Whisper's 80/128-bin tables, and output is mapped to the canonical
  `Transcript` with segment-level timestamps and linearly distributed word timings.
  Word timings are approximate; Whisper timing alignment is not implemented in this
  pass.
- `SAP_CANDLE_DEVICE=auto|cpu|cuda:<n>|metal:<n>` selects the device. Explicit GPU
  selection fails model construction cleanly when unavailable; `auto` falls back to CPU.

Example manifest and pipeline:

```toml
schema = 1
id = "whisper-large-v3"
version = "1.0.0"
name = "Whisper large-v3 (Candle)"
architecture = "whisper"
backend = "native"

[capabilities]
stages = ["asr"]
languages = []
streaming = false
word_timestamps = false
language_detection = true

[license]
spdx = "MIT"
url = "https://github.com/openai/whisper/blob/main/LICENSE"
commercial_use = "allowed"

[weights]
uri = "s3://sap-models/whisper-large-v3-1.0.0/model.tar"
sha256 = "<64-hex>"
size_bytes = 1 # replace with the actual positive byte size when published
```

```toml
[pipeline]
asr = [{ model = "whisper-large-v3", weight = 1.0 }]
```

`SAP_CANDLE_CONCURRENCY` bounds in-flight native inference (default 1 because a loaded
Whisper runtime owns one mutable decoder cache) and `SAP_CANDLE_QUEUE_TIMEOUT_MS`
bounds queue wait (default 30000 ms). Both surfaces return retryable errors rather
than blocking API tasks indefinitely.

## Candle support for Qwen3-ASR (findings)

Checked against `candle-transformers` 0.11.1 (crates.io source) and the pinned
Qwen3-ASR-1.7B config (`Qwen/Qwen3-ASR-1.7B` revision
`7278e1e70fe206f11671096ffdd38061171dd6e5`):

- `candle-transformers` 0.11.1 has Whisper (float and quantized) and Qwen3 text models
  (`qwen3`, `qwen3_moe`, `qwen3_vl`, `quantized_qwen3`), but **no Qwen3-ASR
  implementation**. There is no `qwen3_asr` audio encoder or conditional-generation
  model class.
- The Qwen3-ASR config is `Qwen3ASRForConditionalGeneration` with a `qwen3_asr`
  audio encoder (24 layers, d_model 1024, 16 heads, 128 mel bins, Whisper-style
  feature extractor, `downsample_hidden_size = 480`, window settings) and a Qwen3 text
  thinker with audio special tokens. A faithful port needs:
  1. the Qwen3-ASR audio feature frontend and encoder (including its chunk/window
     handling and downsampling/projection into the text model);
  2. multimodal embedding assembly with the Qwen3 chat template and audio token
     expansion;
  3. greedy generation with token log-probabilities matching `qwen-asr`;
  4. numerical parity tests against the official checkpoint on the evaluation corpus.
- Candle's Qwen3 decoder and generic tensor/quantization support are reusable, and the
  mel frontend is close to Whisper's, so this is a bounded port rather than a new
  framework. Still, it is a new model implementation plus weight-parity work; it was
  **not** implemented here. Until that port exists, configure Qwen3-ASR as a
  `backend = "sidecar"` model and use `native` Whisper where an in-process tier is
  wanted.

## Qwen3-TTS through any_tts (findings)

`any-tts` 0.2.0 is a real, published Candle-based Rust TTS crate (MIT OR Apache-2.0):

- It has a native `ModelType::Qwen3Tts` backend for
  `Qwen/Qwen3-TTS-12Hz-1.7B-CustomVoice` (the same model license family as our current
  Qwen3-TTS service, Apache-2.0), plus VoiceDesign in upstream documentation. Loading
  supports explicit local paths and in-memory `ModelAssetBundle` bytes, which fits the
  #34 verified weight cache; `DeviceSelection::Auto` tries CUDA/Metal then CPU, and
  `qwen3-tts` can be enabled without the other model families via
  `default-features = false`.
- Required Qwen3-TTS assets include model config/tokenizer/weights and the separate
  speech-tokenizer weights (`Qwen3-TTS-Tokenizer-12Hz`), so packaging must cover both
  asset sets.
- Our current TTS path streams HTTP audio chunks from `TtsService`. `any-tts` exposes
  whole-request `synthesize` and a `synthesize_stream` trait method that reports
  whether a backend can produce incremental chunks; the Qwen3-TTS backend currently
  produces complete `AudioSamples` in its main path. Integrating it would need a TTS
  stage contract under #34, streaming/chunking adaptation, and real-GPU quality and
  latency validation. This could replace the broken `vllm_omni` runtime referenced by
  issue #26, but it is not wired into the server yet.

## Failure isolation

Model failures must not take down live API connections:

- The native stage runs inference in a blocking Tokio task and catches panics; the
  backend wraps every stage in `FaultIsolatedTranscriber`, which runs the call in a
  spawned task under a semaphore and maps panics/task failures/queue timeouts to
  `TranscribeError`. Live WebSocket handlers already log provisional transcription
  errors and keep the connection open; workers record the failure and retry.
- In an API-only process (`roles = ["api"]`), a model-pipeline load failure
  (S3/weights/GPU/model construction) is logged and the API keeps serving
  sessions/connections without the pipeline. Worker-only and combined API+worker
  processes fail fast at startup because the worker cannot run without a transcriber. A
  failed manifest reload continues to keep the previous immutable snapshot.
- The workspace release profile uses `panic = "unwind"`, so panic containment still
  works in release builds (verified by `sap-processing`'s `panic_isolation` test).
  Process aborts, a segfault, or a GPU driver reset cannot be contained by Rust task
  boundaries. For those faults, run that model in a separate role/process or keep it on
  the `sidecar` tier. The pipeline supports mixing tiers, so this is a deployment
  choice per model.

## Benchmark and comparison hooks

`crates/sap-processing` exports `benchmark_transcriber`, `BenchmarkReport`,
`BenchmarkSample`, and `report_row`. It runs any `Arc<dyn Transcriber>` at a requested
concurrency, records per-request latency/failures, aggregates min/mean/p95 latency and
wall time, and reads process `VmHWM` from `/proc/self/status` as a peak-RSS proxy.

Suggested comparison procedure (run each backend in a separate process so RSS is
meaningful, same audio clip and concurrency):

1. Build a list of the sidecar HTTP transcriber and the native Candle transcriber (or
   wrap the configured pipeline stages) and call `benchmark_transcriber` with
   `requests = 8`, `concurrency = 1` and then `concurrency = 4`.
2. Record `mean_ms`, `p95_ms`, `elapsed_ms`, `succeeded`, and `peak_rss_kib` for each
   run using `report_row` in a markdown table.
3. For accuracy, run `sap-asr-eval` with the same pinned corpus against the sidecar
   Whisper and the Candle Whisper pipeline; compare per-model WER and language results
   before promoting the native model.

No real-weight speed/memory/correctness numbers are claimed in this repository yet:
the evaluation environment used for this change had no downloaded Whisper/Qwen
weights or GPU. The unit tests exercise mock/failing models, asset extraction, mel
shapes, transcript mapping, concurrency timeouts, and failure isolation; they do not
prove real model accuracy or GPU performance.

## Unverified and follow-up items

- Download real Whisper weights and run `sap-asr-eval` to verify accuracy against
  `services/onnx-whisper` (including language detection and timings).
- Measure real CPU/CUDA latency, memory, and concurrent-session behaviour with the
  benchmark hook; unquantized F32 safetensors are memory-heavy at large-v3 size, so
  quantized/GGUF Whisper loading is a likely follow-up.
- Qwen3-ASR remains sidecar-only until its Candle audio encoder/conditional-generation
  port exists.
- `any_tts` Qwen3-TTS is evaluated but not integrated; streaming and GPU quality
  validation remain open.
