# Discoveries — issue #146 deployment/eval review fixes

- **Default Helm install stays CPU-only**: `gpuWorker.enabled` defaults to `false` now.
  Enabling it without `gpuWorker.config` or `sapConfig` fails `helm template` with a clear
  error, and inline config TOML must include `[pipeline]`. The EKS example explicitly sets
  `gpuWorker.enabled=true` with a dedicated GPU ConfigMap; kind/CI installs use the default
  disabled behavior.
- **Compose opt-in GPU worker**: `gpu-worker` moved from the `gpu` profile to its own
  `gpu-worker` profile so `--profile gpu` only starts GPU TTS services. The example config
  is now valid minimal worker config (`[worker] asr_url`) to avoid an immediate config
  crash-loop; real GPU deployments replace it with `transcribe_cpp` manifests/pipeline.
- **No stale Qwen HTTP eval workflow**: removed Qwen HTTP model entries from
  `eval/models.docker.json` and `eval/models.example.json`; eval README commands use
  Parakeet/Whisper and document that GPU-worker Qwen3 is evaluated through server `e2e`
  (or an external compatible bridge for direct runner comparisons). Long-session docs
  label the old Qwen run historical and no longer instruct `SAP_ASR_PRIMARY_URL` against
  the removed Python service.
