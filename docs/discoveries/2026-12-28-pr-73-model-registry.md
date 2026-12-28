# Discoveries — PR #73: feat(models): add model registry with manifests and validated pipelines

## Model registry and validated pipelines (issue #34)

- **Manifest identity is the model version**: each TOML manifest describes one immutable
  model id/version with one checksummed weight object, declared capability stages,
  licence/commercial-use metadata, and a backend kind. Reload compares new manifests
  against the previous registry snapshot and rejects changing an existing id/version in
  place, so promotion/rollback requires publishing a new version.
- **Commercial use is enforced when a model is selected, not when it is catalogued**:
  registries may hold restricted candidates, but pipeline validation rejects any selected
  model whose licence does not allow commercial use while `commercial_use` (default true)
  is enabled. The error names the model, version and SPDX licence in plain language.
- **Backend validation happens at config load**: the built-in `sidecar` factory validates
  HTTP(S) URLs and wire protocols (`qwen_chat`, `onnx_asr`, `onnx_diarization`) for the
  exact stage before any session starts. Native, ONNX and vendor backends are registered
  through the same `BackendFactory`/stage trait contracts; if no factory is registered at
  config load the pipeline is rejected instead of failing mid-session.
- **Weights are fetched by nodes from S3 with a verified cache**: manifests contain
  `s3://bucket/key` weight URIs; `ModelCache` streams to a temporary file, checks declared
  size and SHA-256, and renames only after verification. Cache paths include the checksum
  so a new version never overwrites retired cached weights.
- **Manifest edits affect later sessions/jobs only**: `ModelPipelineRuntime` hashes manifest
  contents, validates and builds a new immutable snapshot on change, and keeps the previous
  snapshot if the change is invalid. Live sessions capture their snapshot (including the
  ASR transcriber) at start; workers resolve the current full pipeline per job.
