# GPU Transcription Batching (#144) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Transcribe speech segments in parallel and in mixed-recording GPU batches, with bounded memory, fair scheduling, per-segment persistence, failure/OOM/tenant isolation, and configurable limits.

**Architecture:** `sap-processing` gets a shared, bounded `BatchCoordinator` used by `ChunkedTranscriber`; audio is segment-discovered in a streaming pass and segments are submitted as independent `AsrSegment`s so future #132 segmentation can reuse the same path. The transcriber trait gains batch and reader methods. `sap-gpu-worker` forwards batches through the existing child protocol using `transcribe-cpp`'s `run_batch` for supported architectures (Qwen fully batched; Cohere decoder-only with serial per-utterance encoder), adapts batch size on OOM, and exposes batch metrics. Worker input is streamed from the audio store where possible so long recordings do not require full byte buffers.

**Tech Stack:** Rust, Tokio, futures-util, existing JSON-lines GPU child protocol, `transcribe-cpp` 0.6.0, Helm, Postgres-backed stage/quota storage.

**Spec:** GitHub issue Wundero/sap#144 (authoritative). Related: #146, #107, #132, #147.

## Global Constraints

- No fabricated GPU/speed numbers; real-model/GPU verification is manual and explicit.
- No cloud calls or large model downloads.
- Keep `unsafe_code = "deny"`, `missing_docs = "warn"`, `unused_crate_dependencies = "warn"`, clippy `all`/`pedantic`/`nursery`/`cargo` clean for touched packages.
- Format touched packages only; do not run workspace-wide `cargo fmt --check` blindly.
- Preserve existing `ChunkedTranscriber::new` sequential behavior for current callers/tests; production pipeline opts into batching config.
- Never log or merge audio, text, policy hints, tenant ids, or errors across recordings/tenants; errors remain per segment.
- Usage/quota remains settled per job/recording/tenant using that transcript's duration.

## Review Focus

- Mixed-tenant batches: clips with different policies must not share a model batch; one recording's error must never contain or fail another recording's result.
- OOM in a batch: retry only the failed clips with a smaller batch, adapt the limit for later batches, and never retry successful clips.
- Fairness: a long recording with many queued segments must keep interleaving other recordings and never fill every batch while another recording waits.
- Failure isolation: one failed segment leaves peer segment results saved and skips completed segments on retry.
- Memory: queued audio bytes and in-flight segments are bounded; streamed input never buffers the whole 3-hour decoded PCM.

---

### Task 1: Bounded batch scheduler and segment-parallel `ChunkedTranscriber`

**Files:**
- Create: `crates/sap-processing/src/batching.rs`
- Modify: `crates/sap-processing/src/lib.rs` (trait batch method, `AsrSegment`, `BatchConfig`, `BatchMetrics`, `ChunkedTranscriber`, `MultiModelTranscriber` batch, tests)
- Modify: `crates/sap-processing/src/stages.rs` (`BoundAsr::transcribe_batch`)
- Modify: `crates/sap-processing/src/pipeline.rs` (`SharedTranscriber::transcribe_batch`, pipeline build with config)

**Interfaces:**
- `BatchConfig { batch_size, batch_wait_ms, max_parallel_segments, max_queued_bytes, length_bucket_ms }`, `Default` = 4, 20, 8, 32 MiB, 5000; `sequential()` = 1,0,1.
- `AsrSegment { index: i64, start_ms: u64, end_ms: u64, pcm: Vec<i16> }`.
- `Transcriber::transcribe_batch(&self, clips: &[AudioInput<'_>], policy: &TranscribePolicy) -> Vec<Result<Transcript, TranscribeError>>` default sequential.
- `ChunkedTranscriber::{with_batching, transcribe_segments, batch_metrics}`; lazily shared `BatchCoordinator`; policy-grouped, length-bucketed, round-robin fair selection; OOM halves batch; bounded byte semaphore; per-window `StageStore` load/save.

Tests: batch size limit, order preservation with out-of-order completion, similar-length grouping, fairness/interleaving, OOM retry and adaptive limit, failure isolation/persistence/retry skip, policy/tenant separation, bounded queue metrics.

### Task 2: GPU child batch engine and supervisor batch metrics

**Files:**
- Modify: `crates/sap-gpu-worker/src/child.rs` (`Engine::transcribe_batch`, child loop)
- Modify: `crates/sap-gpu-worker/src/engine.rs` (`TranscribeCppEngine` batch via `run_batch`, policy grouping, OOM error propagation, Cohere decoder-only strategy, tests)
- Modify: `crates/sap-gpu-worker/src/supervisor.rs` (batch/clip metrics, OOM crash returns per-clip OOM for adaptive retry, debug log without content)
- Modify: `crates/sap-gpu-worker/src/bin/sap-gpu-test-child.rs` (batch implementation/logging)
- Modify: `crates/sap-gpu-worker/tests/supervisor.rs`

### Task 3: GpuTranscriber batch forwarding and isolation

**Files:**
- Modify: `crates/sap-gpu-worker/src/transcriber.rs` (`transcribe_batch`, per-clip decode/error isolation, stale-model errors per clip)
- Modify: `crates/sap-gpu-worker/tests/supervisor.rs`

### Task 4: Config, pipeline wiring, streaming reader input, metrics/docs

**Files:**
- Modify: `crates/sap-processing/src/lib.rs` (`Transcriber::{supports_reader, transcribe_reader}`, streaming reader decode in `ChunkedTranscriber`, `ProcessingPipeline::transcribe_reader`)
- Modify: `crates/sap-processing/src/pipeline.rs` (`build_with_weights_and_batch`)
- Modify: `services/sap/src/config.rs` (`asr_batch_size`, `asr_batch_wait_ms`, `asr_max_parallel_segments`, validation)
- Modify: `services/sap/src/model_pipeline.rs` (`has_shadow_model_config`, config batch in builds, wrapper forwarding)
- Modify: `services/sap/src/worker.rs` (streamed input path when no embedder/shadow; usage split remains per job)
- Modify: `services/sap/src/cluster.rs` (wrapper forwarding)
- Modify: `services/sap/src/main.rs` (legacy chunked batching config)
- Modify: `charts/sap/values.yaml`, `charts/sap/templates/_helpers.tpl` (GPU worker concurrency default 4, ASR batch env defaults)
- Create: `docs/discoveries/2026-12-30-issue-144-gpu-batching.md`
- Create: `.changeset/pr-144-gpu-batching.md`
- Modify: `docs/model-protocols.md`, `docs/platform-configuration.md`, `docs/model-registry.md`

Tests: reader streaming bounded test, config parse/validation tests, pipeline config wiring, multi-model batch order/failure isolation, worker usage duration split where DB available.

### Task 5: Verification and PR

- [x] Format touched packages, run tests/clippy for `sap-processing`, `sap-gpu-worker`, `sap-server`, Helm check if available.
- [x] Commit atomically with Conventional Commits, push `issue/144-gpu-batching`, open PR against `issue/146-gpu-worker-deploy` with `Refs #144`.
