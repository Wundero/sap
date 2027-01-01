## 0.1.1 (2027-01-01)

### Features

- Speed up diarization with configurable ONNX threads, non-blocking execution, and a single-speaker short-circuit.

#### Support ARM64/Graviton CPU images with architecture-aware checksummed sherpa-onnx downloads,

publish multi-arch CPU images under one tag, log detected CPU model/features at startup,
and place CPU workloads on ARM and GPU workloads on x86 in deployment examples.

### Fixes

- Include third-party license notices in the container images.
