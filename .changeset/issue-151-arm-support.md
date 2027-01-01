---
sap-server: minor
onnx-whisper: minor
onnx-diarization: minor
onnx-parakeet: minor
---

Support ARM64/Graviton CPU images with architecture-aware checksummed sherpa-onnx downloads,
publish multi-arch CPU images under one tag, log detected CPU model/features at startup,
and place CPU workloads on ARM and GPU workloads on x86 in deployment examples.
