# Issue #151 ARM Support Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make every CPU image and Rust test runnable on x86 and ARM, publish one tag per multi-arch CPU image, log detected CPU features, and schedule CPU work on ARM while keeping GPU work x86-only.

**Architecture:** One checked installer script selects and checksum-verifies the sherpa-onnx archive from `TARGETARCH`/`uname -m`. A tiny `sap-cpu` crate detects and logs CPU model/features for the Rust services. CI builds/tests CPU work on native x86 and ARM runners; the image workflow builds each CPU architecture natively, pushes an arch tag, then combines them under one manifest tag with `docker buildx imagetools`. Helm defaults CPU workloads to `kubernetes.io/arch: arm64` and GPU services to `amd64`; ECS placement is documented with `runtimePlatform.cpuArchitecture`.

**Tech Stack:** Bash, Rust, GitHub Actions, Docker/Buildx, Helm, Python unittest.

**Spec:** GitHub issue #151 (`gh issue view 151 --repo Wundero/sap`).

## Global Constraints

- CPU images: `sap-server`, `onnx-whisper`, `onnx-parakeet`, `onnx-diarization` support `linux/amd64` and `linux/arm64` under one tag.
- GPU images: `vllm-qwen3-asr`, `vllm-qwen3-tts`, `torch-chatterbox` remain `linux/amd64` only.
- sherpa-onnx v2.0.4 archives and SHA-256 checksums:
  - amd64: `sherpa-onnx-v2.0.4-linux-x64-shared-lib.tar.bz2` = `aa6c181dc00285bb56ad0c9d7dcce77e536d44e265f96cb87da29cc8761ab242`
  - arm64: `sherpa-onnx-v2.0.4-linux-aarch64-shared-cpu-lib.tar.bz2` = `1d2aa0aa974438cca101bb7cbf54995bf305ac0f6992d058f2b3fe29b5c2008c`
- ARM builds use the baseline target; no `-C target-cpu=native` or Graviton-generation-specific target features.
- Do not use cloud services or deploy anything.

## Review Focus

- An unsupported architecture passed to the installer fails clearly instead of downloading x86 binaries.
- A checksum mismatch stops the build before extraction.
- CPU detection handles x86 `model name` and ARM `/proc/cpuinfo` without `model name` (Graviton part IDs).
- Helm defaults still render and schedule on an ARM kind cluster; users can override node selectors.
- Publishing never emits an arm64 tag for a GPU image.

---

### Task 1: Shared sherpa-onnx installer and ARM Dockerfiles

**Files:**
- Create: `scripts/install-sherpa-onnx.sh`
- Create: `scripts/test_arm_platform.py`
- Modify: `services/onnx-whisper/Dockerfile`, `services/onnx-parakeet/Dockerfile`, `services/onnx-diarization/Dockerfile`
- Modify: `.github/workflows/ci.yml`, `.github/workflows/model-services.yml`

- [ ] Write Python tests for `--print` URL/checksum mapping (both arch aliases, unsupported arch) and checksum failure with a fake `curl`, plus Dockerfile assertions (`ARG TARGETARCH`, installer use, no hardcoded x64 URL).
- [ ] Run the new test; watch it fail because the script and Dockerfiles are not updated.
- [ ] Add `scripts/install-sherpa-onnx.sh` with `--print` mode, arch normalization, download, `sha256sum -c`, and extraction into a destination directory.
- [ ] Use the script from all three CPU ONNX Dockerfiles with `ARG TARGETARCH`; use it in both CI workflows for test libraries.
- [ ] Run Python tests and `bash -n scripts/install-sherpa-onnx.sh`; verify checksums against the release assets if available.

### Task 2: CPU feature detection and startup logging

**Files:**
- Create: `crates/sap-cpu/Cargo.toml`, `crates/sap-cpu/src/lib.rs`
- Modify: `services/sap/src/main.rs`, `services/onnx-whisper/src/main.rs`, `services/onnx-parakeet/src/main.rs`, `services/onnx-diarization/src/main.rs`
- Modify: service `Cargo.toml` files and `Cargo.lock`

- [ ] Write unit tests in `sap-cpu` for x86 `model name`, ARM part-to-CPU mapping, unknown ARM implementer/part fallback, and current-architecture detection.
- [ ] Run `cargo test -p sap-cpu`; watch it fail to compile before the crate exists.
- [ ] Implement `CpuInfo::detect()` and `sap_cpu::log_startup()`: architecture, CPU model (x86 model name or ARM implementer/part with Graviton N1/V1/V2 names), runtime-detected feature list, logical CPU count; log one info event.
- [ ] Call `sap_cpu::log_startup()` after tracing initialization in the server and three ONNX service binaries.
- [ ] Run `cargo test -p sap-cpu`, then format/clippy touched packages.

### Task 3: ARM Rust tests and multi-arch CPU image CI/publishing

**Files:**
- Modify: `.github/workflows/ci.yml`
- Modify: `.github/workflows/model-services.yml`
- Create: `.github/workflows/images.yml`
- Extend: `scripts/test_arm_platform.py`

- [ ] Add tests asserting workflow YAML text/config: platform and server-image matrix on `ubuntu-latest` and `ubuntu-24.04-arm`; CPU model images build on both; image workflow builds four CPU images on both arch runners, combines them with `imagetools create` under one tag, and builds GPU images on x64 only.
- [ ] Run tests and watch them fail.
- [ ] Matrix the platform job and server-image job (kind/Helm install stays ARM-only) across x86/ARM.
- [ ] Add CPU model image build+architecture smoke jobs on both runners in `model-services.yml`.
- [ ] Add `images.yml` triggered by `workflow_dispatch` tag input or `v*` tags: native per-arch CPU builds/pushes to `ghcr.io/<owner>/<image>:<tag>-<arch>`, manifest job creates `<tag>`, GPU job builds/pushes `amd64` only.
- [ ] Run Python workflow/Dockerfile tests and validate YAML parsing locally.

### Task 4: Helm/ECS placement and architecture docs

**Files:**
- Modify: `charts/sap/values.yaml`, `charts/sap/templates/job-migrate.yaml`, `charts/sap/examples/eks-values.yaml`
- Modify: `scripts/check-helm-chart.sh`
- Create: `docs/platform-ecs.md`
- Modify: `docs/platform-deployment.md`, `docs/platform-kubernetes.md`, `docs/releasing.md`, `README.md`
- Create: `.changeset/issue-151-arm-support.md`, `docs/discoveries/2026-12-29-issue-151-arm-support.md`

- [ ] Extend `scripts/check-helm-chart.sh` to assert default CPU workloads (`api`, `worker`, migration hook, three ONNX services) select `kubernetes.io/arch: arm64` and GPU services select `amd64`; extend Python docs test to check image architecture table and ECS ARM64/X86_64 examples.
- [ ] Run checks; watch them fail.
- [ ] Set chart defaults, render migration nodeSelector, update EKS example comments/docs with CPU Karpenter NodePool and override instructions.
- [ ] Add ECS placement guide with CPU ARM64 / GPU X86_64 task-definition examples; document multi-arch publishing, CPU logging, and supported architectures.
- [ ] Add changeset and discovery file; validate changeset and docs tests.
- [ ] Commit atomically, push, open PR with `Refs #151`.
