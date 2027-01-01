# Shared Rust GPU Speech Worker (#146) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Run every GPU speech-recognition model on a machine from one Rust worker, with `transcribe-cpp` models isolated in a restarted child process, GGUF checksum/precision manifests, audit/health/metrics, and the Python Qwen ASR service removed.

**Architecture:** A new `sap-gpu-worker` crate owns the parent/child JSON-lines protocol, child process supervisor, fake test child, and a `transcribe-cpp` engine behind the `engine` feature. The existing `sap` binary starts itself as `sap gpu-child`; the worker parent owns Postgres work and never calls the C++ library. A new `transcribe_cpp` model backend plugs into the existing model registry/pipeline, with one shared child for all models by default (per-model isolation configurable). Helm and Compose replace the Python Qwen ASR service with one GPU worker workload using the same image.

**Tech Stack:** Rust, Tokio process/pipe, serde_json JSON-lines, base64, `transcribe-cpp` 0.6.0 (MIT, GGUF, optional feature), Postgres, Axum health/metrics, Helm, Docker Compose.

**Spec:** GitHub issue Wundero/sap#146 (authoritative). Related context only: #136, #139, #143, #151.

## Global Constraints

- Never add Python to sap; remove `services/vllm-qwen3-asr` and all active wiring.
- Do not change `panic = "abort"` (that belongs to #139).
- No cloud services; no downloading large model weights. Real GPU/model measurements are manual hardware verification, never fabricated.
- Keep workspace lints: `unsafe_code = "deny"`, `missing_docs = "warn"`, `unused_crate_dependencies = "warn"`, clippy `all`/`pedantic`/`nursery`/`cargo` with `-D warnings` for touched packages.
- Do not run workspace-wide `cargo fmt --check`; format touched packages.
- GPU build is x86 only; CPU builds (including ARM #151) must keep compiling without CUDA.
- A crashing/hanging child must not take the parent worker down; a clip that crashes twice is failed and not retried again; repeated child crashes mark the node unhealthy and stop restarts.
- Audit records must include exact model id, immutable version, weight checksum, and precision.
- `transcribe-cpp` 0.6.0 has no given-text scoring API; record that finding and estimate separately instead of inventing an API.

## Review Focus

- Child process exits between spawning and loading, or during load, while another model is already loaded in the shared child: parent must restart and reload all models in that child.
- Batch request where one clip kills the child: other clips in the batch must succeed on one-at-a-time retry, and the killer clip must fail after two crashes without failing subsequent clips.
- Child hangs rather than crashes: timeout must kill and reap the child before restart so no GPU-owning process remains.
- Repeated crashes: circuit opens, process spawning stops, node readiness/cluster advertisement becomes unhealthy, and later calls fail fast.
- Model manifests with `backend = "transcribe_cpp"`: missing precision, non-GGUF weight filename, missing/invalid GPU memory requirement, or total GPU memory exceeding the machine must fail with a clear startup error.
- Old manifests without `precision`, and non-GPU pipelines, must continue validating and auditing unchanged.

---

## PR 1 — `issue/146-shared-gpu-worker` (base: `main`)

### Task 1: `sap-gpu-worker` protocol, child loop, and supervisor crash recovery

**Files:**
- Create: `crates/sap-gpu-worker/Cargo.toml`
- Create: `crates/sap-gpu-worker/src/lib.rs`
- Create: `crates/sap-gpu-worker/src/protocol.rs`
- Create: `crates/sap-gpu-worker/src/child.rs`
- Create: `crates/sap-gpu-worker/src/supervisor.rs`
- Create: `crates/sap-gpu-worker/src/bin/sap-gpu-test-child.rs`
- Create: `crates/sap-gpu-worker/tests/supervisor.rs`
- Modify: `Cargo.toml` (workspace member auto via `crates/*`, workspace deps if needed)

**Interfaces:**
- `ModelSpec { id, version, precision, architecture, weights_path, backend, device, gpu_memory_mb }`
- `ClipPolicy { language, prompt, keyterms, hints }`; `Clip { audio: Vec<u8> /* f32 LE 16 kHz mono */, policy }`
- `ChildRequest::{Load, Transcribe, Ping, Shutdown}`, `ChildResponse::{Ready, Loaded, Result, Pong, Error}`
- `Engine::load(&ModelSpec) -> Result<LoadedModel, String>`, `Engine::transcribe(&str, &Clip) -> Result<Transcript, String>`
- `run_child_loop(engine, reader, writer)`; `SupervisorConfig`; `GpuSupervisor::{new, ensure_model, transcribe, transcribe_batch, shutdown, health_snapshot}`

- [ ] **Write failing integration tests** in `tests/supervisor.rs` using `sap-gpu-test-child` as a real subprocess (normal, kill-on-marker, abort-on-marker, hang-on-marker, error-on-marker, twice-crash marker, start log, pid log, restart-load delay):
  - `normal_batch_returns_transcripts`
  - `child_kill_restarts_and_retries_clip`
  - `batch_crash_retries_clips_individually_and_isolates_bad_clip`
  - `clip_crashing_twice_is_failed_and_not_retried_again`
  - `hung_child_is_killed_and_retried`
  - `repeated_crashes_open_circuit_and_stop_spawning`
  - `restart_time_is_measured_and_crashed_child_is_gone`
- [ ] **Run tests** `cargo test -p sap-gpu-worker` and verify they fail because crate API is missing.
- [ ] **Implement protocol** with compact JSON-lines framing, base64 audio bytes, frame size limit, and protocol version handshake.
- [ ] **Implement child loop** with `Engine` trait and initial `Ready` message; unknown model and engine errors return per-clip `Error` results without crashing; stdin EOF exits cleanly.
- [ ] **Implement supervisor**: spawn `ChildCommand` with `kill_on_drop(true)`, read `Ready` with load timeout, send `Load`, serialize requests per child slot, enforce transcribe timeout, classify transport/timeout as crash, kill+reap, track restart duration, reload all slot models on restart, implement batch crash fan-out retry with `max_clip_crashes` (2), consecutive-crash circuit breaker, shared vs per-model slot modes, and health snapshot (`healthy`, `crashes_total`, `restarts_total`, `last_restart_seconds`, per-model loaded/error).
- [ ] **Run** `cargo fmt -p sap-gpu-worker`, `cargo test -p sap-gpu-worker`, and `cargo clippy -p sap-gpu-worker --all-targets -- -D warnings`; commit `feat(gpu-worker): add crash-isolated child supervisor`.

### Task 2: `transcribe-cpp` engine and GpuTranscriber adapter

**Files:**
- Create: `crates/sap-gpu-worker/src/engine.rs`
- Create: `crates/sap-gpu-worker/src/transcriber.rs`
- Modify: `crates/sap-gpu-worker/Cargo.toml` (optional `transcribe-cpp = { version = "0.6.0", default-features = false }`, feature `engine`)
- Create: `crates/sap-gpu-worker/tests/engine_support.rs` (compile-gated pure tests only; no real weights)

**Interfaces:**
- `TranscribeCppEngine` implementing `Engine` under `#[cfg(feature = "engine")]`; maps `Clip.policy` (`language`, `prompt`, keyterms/hints -> `vocabulary`) to `transcribe_cpp::RunOptions`, runs one `Session` per loaded model, maps segments/words to canonical `Transcript`.
- `GpuTranscriber` implements `sap_processing::Transcriber`, decodes input with `decode_pcm16k`, converts to f32 LE, calls supervisor, returns canonical transcript; `models()` returns `ModelInfo` with manifest id; model identity includes precision.

- [ ] **Write failing unit tests** for policy mapping and transcript mapping they can be pure helpers with no native library: language/keyterms/prompt mapping and empty-segment fallback utterance; run and verify red.
- [ ] **Implement engine and transcriber adapter**; feature-gate native dependency so default CPU test builds don't need CUDA.
- [ ] **Run** `cargo test -p sap-gpu-worker`, `cargo test -p sap-gpu-worker --features engine` (if native build succeeds), clippy for default and engine feature; commit `feat(gpu-worker): add transcribe-cpp engine and transcriber`.

### Task 3: Plan + discovery + changeset for PR 1

**Files:**
- Create: `docs/superpowers/plans/2026-12-29-issue-146-shared-gpu-worker.md`
- Create: `docs/discoveries/2026-12-29-issue-146-gpu-child-supervisor.md`
- Create: `.changeset/pr-146-gpu-worker-supervisor.md` (`sap-server: minor`)

- [ ] Record findings: transcribe-cpp 0.6.0 concurrency one compute per model, no scoring API for #143 (estimate upstream C API `transcribe_score`-style token logprobs for a supplied text plus Rust wrapper; ~1–2 weeks), child reaping/stdin EOF orphan prevention, and no real GPU/weights verified.
- [ ] Validate changeset with `python3 scripts/validate_changesets.py`; commit `docs(gpu-worker): document issue 146 supervisor findings`.

---

## PR 2 — `issue/146-gpu-worker-runtime` (base: `issue/146-shared-gpu-worker`)

### Task 4: Registry precision, `transcribe_cpp` backend, GPU memory preflight

**Files:**
- Modify: `crates/sap-processing/src/registry.rs` (`BackendKind::TranscribeCpp`, `ModelManifest::precision`, `ModelBinding::precision`, validation)
- Modify: `crates/sap-processing/src/pipeline.rs` (validate/prepare unchanged; tests)
- Modify: `crates/sap-processing/src/compliance.rs` (treat transcribe_cpp as local/self-hosted by default)
- Create: `crates/sap-gpu-worker/src/factory.rs` (`GpuBackendFactory` implementing `BackendFactory`, holds `Arc<GpuSupervisor>`)
- Modify: `crates/sap-gpu-worker/src/lib.rs` export factory/transcriber/types
- Modify: `services/sap/src/backends.rs` (register GPU factory and return handle)
- Modify: `services/sap/src/config.rs` (`GpuWorkerConfig` parsing from `[gpu_worker]` + env)
- Modify: `services/sap/src/model_pipeline.rs` (create GPU factory, preflight GPU memory check, expose health/metrics, shutdown)
- Modify: `services/sap/src/main.rs` (configure backends/pipeline, shutdown child, cluster draining on health transition)

**Interfaces:**
- `ModelManifest`/`ModelBinding` optional `precision: Option<String>`; `transcribe_cpp` requires non-empty safe precision, `.gguf` weight filename, and `gpu_memory_mb > 0`.
- `GpuWorkerConfig { backend, device, isolation, load_timeout_seconds, transcribe_timeout_seconds, max_consecutive_crashes, max_clip_crashes, restart_backoff_ms, memory_mb, health_bind }`; defaults backend `auto`, shared isolation, load 300 s, transcribe 120 s, max consecutive crashes 3, max clip crashes 2, backoff 100 ms.
- `validate_gpu_memory(pipeline, available_mb) -> Result<(), String>` sums `gpu_memory_mb` for `transcribe_cpp` bindings; clear error lists models and required/available MB.
- `GpuBackendFactory::ensure_model` called in `build_asr` with verified cached weight path; one shared supervisor serves all models.

- [ ] **Write failing tests**: manifest accepts transcribe_cpp GGUF with precision/gpu memory; rejects missing precision, `.bin` weights, missing gpu memory, non-asr stage; default compliance resolves local; memory fit rejects sum over available with model names and accepts fit; config parses `[gpu_worker]` and env; backend factory builds stage for transcribe_cpp.
- [ ] **Implement registry/backend/config/preflight** and wire into `ModelPipelineRuntime`; update existing tests for new `ModelBinding`/manifest defaults.
- [ ] **Run** touched-package fmt/tests/clippy: `sap-processing`, `sap-gpu-worker`, `sap-server`.
- [ ] Commit `feat(gpu-worker): add transcribe_cpp backend and GPU memory preflight`.

### Task 5: Audit precision and exact model identity

**Files:**
- Modify: `services/sap/src/audit.rs` (include `parameters.precision` when binding declares precision)
- Modify: `crates/sap-gpu-worker/src/transcriber.rs` (provenance/manifest identity)
- Modify: `docs/model-audit.md`, `docs/model-registry.md`
- Test: `services/sap/src/audit.rs` unit test; `crates/sap-processing/src/registry.rs` tests

- [ ] **Write failing audit test** asserting a transcribe_cpp binding's audit record parameters include exact `precision`, plus unchanged records for manifests without precision.
- [ ] **Implement** precision parameter and docs.
- [ ] **Run** tests/clippy for touched packages; commit `feat(audit): record model precision on audit entries`.

### Task 6: Health, metrics, worker health listener, and cluster unhealthy marking

**Files:**
- Create: `services/sap/src/health.rs` (shared router: `/health`, `/ready`, `/metrics`)
- Modify: `services/sap/src/api.rs` (public `/metrics`; `/ready` 503 if GPU worker unhealthy; register route)
- Modify: `services/sap/src/config.rs` (`SAP_HEALTH_BIND` / `server.health_bind` optional worker health listener)
- Modify: `services/sap/src/main.rs` (spawn health listener for worker/GPU role; monitor GPU health and update cluster `draining`; `/metrics` wiring)
- Modify: `crates/sap-gpu-worker/src/supervisor.rs` (Prometheus snapshot/text)
- Test: `crates/sap-gpu-worker/tests/supervisor.rs` metrics snapshot test; `services/sap/src/health.rs` unit tests for rendering and readiness; existing openapi route tests update if needed.

**Metrics:** `sap_gpu_healthy`, `sap_gpu_model_ready{model,version,precision}`, `sap_gpu_child_crashes_total`, `sap_gpu_child_restarts_total`, `sap_gpu_child_last_restart_seconds`, `sap_gpu_requests_total{model,outcome}`.

- [ ] **Write failing tests** for per-model readiness/status and restart/crash counters in metrics text, `/ready` 503 when unhealthy and 200 when healthy/draining behavior.
- [ ] **Implement** health/metrics listener and cluster `update_local(draining)` on transition.
- [ ] **Run** tests/clippy; add discovery file `docs/discoveries/2026-12-29-issue-146-gpu-health.md`; commit `feat(gpu-worker): expose GPU model health and metrics`.

### Task 7: Changeset for PR 2

- [ ] Create `.changeset/pr-146-gpu-worker-runtime.md` and validate; commit `docs(gpu-worker): add runtime changeset`.

---

## PR 3 — `issue/146-gpu-worker-deploy` (base: `issue/146-gpu-worker-runtime`)

### Task 8: Helm and Compose single GPU worker; remove Python Qwen ASR

**Files:**
- Delete: `services/vllm-qwen3-asr/` (all files)
- Modify: `Cargo.toml` (remove exclude entry)
- Modify: `knope.toml` (remove vllm-qwen3-asr package)
- Modify: `.github/workflows/ci.yml` (remove python matrix entry; kind install disable `gpuWorker.enabled=false`, remove vllm-qwen3-asr model set; add Helm check remains)
- Modify: `.github/workflows/model-services.yml` if it mentions qwen asr
- Create: `charts/sap/templates/deployment-gpu-worker.yaml`
- Modify: `charts/sap/templates/_helpers.tpl` (remove `SAP_ASR_PRIMARY_URL` pointing at vllm-qwen3-asr; add `gpuWorkerEnvDefaults`)
- Modify: `charts/sap/values.yaml` (remove modelServices.vllm-qwen3-asr; add gpuWorker block: enabled, replicaCount, image, concurrency, queues `["gpu"]`, GPU 1, resources, env/extraEnv, probes `/ready` on health port, nodeSelector/tolerations/etc., healthBind `0.0.0.0:8081`)
- Modify: `charts/sap/examples/eks-values.yaml` (replace qwen asr model service with gpuWorker image/volume)
- Modify: `charts/sap/templates/NOTES.txt`, `scripts/check-helm-chart.sh` (expect 5 model services, gpu-worker deployment, GPU resources >= 3, ClusterIP >= 6, 5 network policies)
- Modify: `docker/platform-compose.yml` (remove vllm-qwen3-asr; add gpu-worker profile `gpu` using sap-server image, worker role, worker key, queue gpu, health bind 8081, GPU reservation, models mount)
- Modify: `docker/env/*.env` (remove vllm-qwen3-asr endpoint; keep TTS endpoints)
- Modify: `scripts/fetch-models.sh` (remove Python Qwen HF download; note GGUF weights use model cache/S3)
- Modify: `README.md`, `CONTRIBUTING.md`, `AGENTS.md`, `docs/platform-deployment.md`, `docs/platform-kubernetes.md`, `docs/platform-configuration.md`, `docs/platform-testing.md`, `docs/asr-pipeline.md`, `docs/model-registry.md`, `docs/model-evaluation.md`, `docs/long-session-e2e.md`, `docs/releasing.md`, `eval/README.md` (replace Qwen service references with GPU worker / model manifest workflow; active tests instructions without Python ASR)
- Create: `services/sap/Dockerfile.gpu` (x86-only CUDA-enabled transcribe-cpp build using `--features gpu-transcribe` and `TRANSCRIBE_CMAKE_ARGS=-DTRANSCRIBE_CUDA=ON`; clear comments; unverified here) or adapt `services/sap/Dockerfile` with build args if simpler; document x86 GPU image.
- Create: `.changeset/pr-146-gpu-worker-deploy.md`

**Interfaces:**
- `services/sap` Cargo features: `gpu-transcribe = ["sap-gpu-worker/engine"]`; `sap gpu-child` subcommand available when built with feature; default CPU image includes feature with CPU transcribe-cpp (or GPU image carries it). Helm `gpuWorker.image` default `sap/sap-server`, GPU count 1, toleration `nvidia.com/gpu:NoSchedule`, probes on health port.
- Helm `gpuWorker` mounts same `sapConfig` and audio/model volumes; `SAP_WORKER_QUEUES` defaults `"gpu"`, `SAP_HEALTH_BIND=0.0.0.0:8081`; worker deployment no longer points `SAP_ASR_PRIMARY_URL` at a removed service.

- [ ] **Write failing checks** by updating `scripts/check-helm-chart.sh` expectations and running it before templates (fails for missing gpu-worker / stale qwen).
- [ ] **Implement Helm/Compose/CI/docs removal** and Dockerfile GPU build; run `docker compose config` for default/full/gpu/asr env files.
- [ ] **Run** `scripts/check-helm-chart.sh` (if helm available; otherwise validate YAML/templates via installed helm/docker fallback and report), `python3 scripts/validate_changesets.py`, grep check no active `vllm-qwen3-asr` references outside historical discoveries/plan.
- [ ] Commit `feat(deploy): run GPU speech models in one Rust worker` and `chore: remove Python Qwen ASR service` (atomic commits).

### Task 9: Final verification and discovery

- [ ] Add `docs/discoveries/2026-12-29-issue-146-gpu-worker-deploy.md` covering Helm/Compose wiring, queue/health behavior, unverified GPU image/real weights, and manual checklist.
- [ ] Run touched package fmt/tests/clippy and record exact results; commit and push branches; open stacked PRs referencing `Refs #146` (not `Closes #146`).
