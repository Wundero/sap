# Discoveries — issue #146: single GPU worker deployment and Python ASR removal

- **One workload replaces the GPU ASR sidecar**: Helm now renders one
  `gpu-worker` Deployment (image `sap-server-gpu`, one `nvidia.com/gpu`, GPU taint
  toleration, health port with `/health`, `/ready`, `/metrics` probes) instead of a
  `vllm-qwen3-asr` model Deployment/Service/NetworkPolicy. TTS services remain separate
  Python workloads (`vllm-qwen3-tts`, `torch-chatterbox`).
- **Separate GPU config**: `gpuWorker.config` mounts a dedicated `gpu-worker.toml`
  ConfigMap (or existing ConfigMap) so API/CPU-worker pods do not inherit GPU model
  manifests and fail their last-mile memory preflight on non-GPU machines. Compose uses
  `SAP_GPU_CONFIG` (default `docker/gpu-worker.example.toml`) for the same reason.
  Jobs for the GPU worker use the `gpu` queue by default (`SAP_WORKER_QUEUES=gpu`).
- **Default-off GPU worker/Compose profile**: Helm defaults `gpuWorker.enabled=false`
  and refuses to render when enabled without `gpuWorker.config`/`sapConfig` containing a
  `[pipeline]`; the EKS example enables it explicitly. Compose keeps GPU TTS on
  `--profile gpu` and puts `gpu-worker` on an opt-in `gpu-worker` profile with a minimal
  valid fallback config; `--profile gpu` alone cannot crash-loop the worker.
- **Eval/docs cleanup**: `eval/models.docker.json` and `eval/models.example.json` no
  longer advertise the removed Qwen HTTP sidecar on `localhost:8085`/`8081`; eval
  instructions use Whisper/Parakeet and explain that Qwen3 is evaluated via server `e2e`
  with the GPU pipeline (or a caller-supplied compatible HTTP bridge). Long-session docs
  use `--profile gpu-worker` and treat `SAP_ASR_PRIMARY_URL` as an optional legacy HTTP
  bridge rather than the removed Python service.
- **GPU image is x86-only**: `services/sap/Dockerfile.gpu` builds the same `sap` binary
  with `--features gpu-transcribe` and `TRANSCRIBE_CMAKE_ARGS=-DTRANSCRIBE_CUDA=ON` on
  CUDA devel/runtime images. This image was not built in this environment (no GPU/CUDA
  validation here); the CPU `services/sap/Dockerfile` remains unchanged and feature-gated
  so non-GPU images stay portable.
- **Python Qwen ASR removed**: `services/vllm-qwen3-asr`, its workspace/knope/CI matrix
  entries, Compose service, Helm model service, env endpoints, model fetch block, and
  active deployment/testing docs are removed. Historical discovery/archive entries and
  the issue plan retain the name for context. GGUF weights and manifests are fetched
  through the verified model registry/S3 cache instead of a host-side Hugging Face
  script.
- **Manual verification needed**: real Helm/Kind install with `gpuWorker.enabled=true`
  and a GPU node, Docker GPU image build/CUDA runtime, actual Qwen/Cohere GGUF weights,
  accuracy/speed/VRAM/restart/encoder-batch measurements, and Cohere/Qwen scoring for
  #143 remain unverified here.
