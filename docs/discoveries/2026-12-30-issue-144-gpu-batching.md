# Discoveries — issue #144: GPU transcription batching

- **Shared scheduler lives in `ChunkedTranscriber`**: one pipeline snapshot's
  `ChunkedTranscriber` is shared by all worker jobs, so concurrent recordings share its
  `BatchCoordinator`. Cross-recording mixing therefore needs worker concurrency above 1;
  the Helm GPU worker now defaults `gpuWorker.concurrency` to 4 (still configurable via
  `SAP_WORKER_CONCURRENCY`). `ChunkedTranscriber::new` keeps the legacy sequential config
  for existing callers and tests; production builds use `with_batching`.
- **Policy/tenant isolation and ordering**: pending clips are grouped by the worker's
  `tenant:app` isolation key (set on the non-serialized `TranscribePolicy.batch_isolation_key`
  field), serialized policy (language, prompt, keyterms, hints, compliance), and duration
  bucket before batching, so same-policy or different-policy tenants never share a model
  batch. Each clip owns a oneshot result slot; failures only fail their own slot, and
  results are merged in segment index order regardless of completion order. Stage results remain keyed by job,
  audio, policy, and model identity in the existing `processing_stage_results` table;
  processed-audio quota/cost still settles from each recording's own transcript duration
  in its own tenant.
- **Fairness and memory bounds**: selection round-robins across recording ids ordered by
  oldest pending clip and rotates away from the last policy/length group when another
  group waits, so a busy recording or bucket cannot starve others. Per-recording
  in-flight segments are capped by `asr_max_parallel_segments` and encoded bytes by the
  queue byte budget; unpolled segment futures are counted and PCM is dropped after WAV
  encoding. Streaming input uses bounded channel capacity 2 between reader/decoder and
  decoder/windower, a bounded decoder PCM buffer, and `next_pcm` streams finish PCM into
  the windower instead of collecting it; pushing without draining returns a backpressure
  error. Backpressure preserves the overflowing decoded chunk in the bounded buffer
  (soft cap + one decoded chunk) and `push_with`/`push_into` drain and retry without
  dropping samples. Live-session restore, `LiveTrack::push_encoded`, and rolling
  correction stream/drain into their pending buffers and have >30s compressed-regression
  tests. A real 3-hour RSS run was not executed in this offline environment (manual
  hardware check below).
- **`transcribe-cpp` batch reality (0.6.0)**: `Session::run_batch` is available and used
  by `TranscribeCppEngine` for supported architectures, chosen from the loaded model's
  `Model::arch()` rather than the manifest label. Qwen3-ASR and Parakeet run batched
  encoder/prefill and decode. Cohere/Cohere-v2 and Whisper batch only the decoder step
  loop; the C++ library keeps the compute-bound encoder serial per utterance/clip, so
  those speedups are decoder-only and should not be described as full-model batching.
  Models without a known batch strategy run clips serially in the child. Both single and
  batch arms map engine outcomes through `map_transcribe_result` (batch via
  `map_batch_results`), so a truncated/repetition clip with partial text returns a
  finished transcript plus `output_truncated`/`output_repetition` warning instead of
  failing the job; batch cancellation uses the request cancel handle. Batch clips with
  different policies are split into separate `run_batch` groups; whole-batch arguments
  are built from the first clip in each identical-policy group. The supervisor further
  splits a batch under the 128 MiB child frame cap (base64+policy size with 64 KiB
  headroom) and returns a per-clip error for a single oversized clip. Multi-model
  batching indexes per-clip results by model position, so a short model response cannot
  shift another model's result and skipped-language provenance is kept on every clip.
- **OOM adaptation and panics**: when a batch returns per-clip out-of-memory errors (or
  the batch call returns an OOM error), the coordinator halves its learned batch limit
  down to 1, re-splits queued chunks against the new limit, and retries only the failed
  clips; successful clips are not repeated. After OOM, two clean full batches cool down
  before the limit increases toward the configured maximum so recovery does not
  immediately re-probe a failing size. Inner model panics are caught per batch so
  callers fail with an error instead of hanging queued submissions. If a native OOM
  terminates the child without returning an error status, the existing supervisor crash
  path still restarts and retries clips one at a time; detecting that case as OOM
  automatically needs real driver/model evidence.
- **Metrics/config**: GPU health snapshots now expose `sap_gpu_batch_requests_total`,
  `sap_gpu_clips_total`, and `sap_gpu_batch_max_clips` alongside existing
  crash/restart/request counters. Worker config adds `asr_batch_size` /
  `SAP_ASR_BATCH_SIZE` (default 4, 1..=64), `asr_batch_wait_ms` / `SAP_ASR_BATCH_WAIT_MS`
  (default 20, 0 allowed), and `asr_max_parallel_segments` /
  `SAP_ASR_MAX_PARALLEL_SEGMENTS` (default 8); Helm renders these with `kindIs "invalid"`
  null checks so a configured `0` wait is preserved.
- **Wrapper forwarding**: `LoadTrackingTranscriber`, `DynamicTranscriber`, and
  `SharedTranscriber` forward `transcribe_tracked`, `transcribe_output` (preserving
  speaker embeddings), `transcribe_batch`, metadata, reader/source paths, and streaming
  hooks, so wrapped non-streaming worker paths keep `asr_window` checkpoint resume and
  provenance. `LoadTrackingTranscriber::open_stream` returns a tracked session wrapper
  that holds the active request guard until the live stream is dropped so cluster load
  advertisements count open live streams. Tests cover wrapper resume through the worker,
  dynamic forwarding, active live-stream counting, and batch indexed per-model results
  with short-output handling and skipped-language provenance.
- **Testing without hardware**: fake batch transcribers and the fake GPU child exercise
  batching, order preservation, length grouping, fairness, OOM retry/limit reduction,
  failure isolation, retry skipping, policy separation, bounded queue metrics, streamed
  reader input, and per-tenant processed-audio usage settlement. Real-model transcript
  differences one-at-a-time vs batched, Cohere encoder timing, GPU utilization, and a
  real 3-hour RSS run are **not measured here** and remain manual checks.
- **Manual hardware verification checklist**: on a GPU node with real Qwen3-ASR and Cohere
  GGUFs, run (1) one long recording with batching disabled (`SAP_ASR_BATCH_SIZE=1`,
  `SAP_ASR_MAX_PARALLEL_SEGMENTS=1`) and enabled, and (2) many short recordings with
  concurrency 1 vs 4 and the same batch settings. Record wall time, GPU utilization,
  peak RSS, and compare batch vs single transcripts for accepted small differences; do
  not publish speedup numbers from CPU/fake runs.
