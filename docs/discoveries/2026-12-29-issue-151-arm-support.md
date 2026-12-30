# Discoveries — issue #151: ARM support

- **sherpa-onnx v2.0.4 asset names differ by architecture**: x86 uses
  `sherpa-onnx-v2.0.4-linux-x64-shared-lib.tar.bz2` (SHA-256
  `aa6c181dc00285bb56ad0c9d7dcce77e536d44e265f96cb87da29cc8761ab242`), while ARM uses
  `sherpa-onnx-v2.0.4-linux-aarch64-shared-cpu-lib.tar.bz2` (SHA-256
  `1d2aa0aa974438cca101bb7cbf54995bf305ac0f6992d058f2b3fe29b5c2008c`). Both archives
  unpack one top-level directory containing `lib/`. `scripts/install-sherpa-onnx.sh`
  now centralizes alias normalization (`amd64`/`x86_64`, `arm64`/`aarch64`), archive
  selection, SHA-256 verification, and extraction for Dockerfiles and CI.
- **CPU images publish under one tag without QEMU**: the `Images` workflow builds each
  CPU image natively on `ubuntu-latest` (amd64) and `ubuntu-24.04-arm` (arm64), pushes
  per-arch tags, then runs `docker buildx imagetools create` to produce the single
  multi-arch tag. GPU images build only on `ubuntu-latest` with `--platform linux/amd64`.
  This avoids adding third-party Docker actions or emulation to the Actions allowlist.
- **Main Rust tests now run on ARM in CI**: the earlier Candle `gemm-f16`/`gemm-common`
  0.19.0 AArch64 FP16 assembler failure noted on 2026-12-28 did not reproduce when
  cross-checking `gemm-f16` with Rust 1.101.0 for `aarch64-unknown-linux-gnu`; the
  platform job now matrixes x86 and ARM. Real ARM test execution and service health
  checks still require CI/manual runners since the local host is x86_64.
- **CPU detection is runtime-based**: `crates/sap-cpu` reads `/proc/cpuinfo` for the
  model (including ARM implementer/part mapping for Neoverse N1/V1/V2 = Graviton
  2/3/4) and uses `is_x86_feature_detected!`/`is_aarch64_feature_detected!` for runtime
  features. It logs one `CPU detected` event in `sap-server` and the three ONNX CPU
  services. Images use the baseline `aarch64-unknown-linux-gnu` target, with no
  `target-cpu=native` flags, so one ARM image serves all Graviton generations.
- **Helm defaults encode placement**: API, worker, migration hook, and the three CPU
  ONNX services default to `nodeSelector: {kubernetes.io/arch: arm64}`; GPU model
  services default to `kubernetes.io/arch: amd64`. `migrations.nodeSelector` was added
  to the migration Job template. The EKS example keeps the defaults, and
  `docs/platform-kubernetes.md` now includes an ARM CPU Karpenter NodePool.
- **There was no ECS setup in the repository**: issue #151 still asks for ECS placement,
  so `docs/platform-ecs.md` provides task-definition examples using
  `runtimePlatform.cpuArchitecture: ARM64` for CPU work and `X86_64` EC2 GPU capacity
  for GPU work. The ECS example does not apply or deploy anything.
- **Manual verification remaining**: model image health checks require model weights
  mounted at `/models`, and cross-architecture transcript comparisons, Graviton3/4/5
  and Fargate ARM tinyasr measurements (#150), and real cluster/ECS placement checks
  cannot run on this x86_64 host without weights/cloud access.
