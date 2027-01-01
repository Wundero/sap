# gemm-common 0.19.0 aarch64 inline-asm target features

`candle-core 0.11.1` pulls in `gemm 0.19.0` -> `gemm-f16 0.19.0` ->
`gemm-common 0.19.0`. On aarch64, Rust 1.101/LLVM rejects the f16 vector
inline-asm helpers in `gemm-common` (`vmulq_f16`, `vaddq_f16`, `vfmaq_f16`,
`vfmaq_laneq_f16`) with `error: instruction requires: fullfp16`: the helpers
were missing `#[target_feature(enable = "fp16")]` even though their callers
run under runtime `is_aarch64_feature_detected!("fp16")` checks.

`gemm-common` 0.19.0 is still the newest crates.io release and upstream `main`
has not yet annotated those functions. The workspace now patches the crate
with `[patch.crates-io]` to `vendor/gemm-common`, which only adds
`#[target_feature(enable = "fp16,neon")]` to those four helpers. Runtime CPU
feature detection in `Neon`/`NeonFp16::try_new` is unchanged, so non-fp16 ARM
CPUs still fall back to software paths. The vendored crate keeps its MIT
`LICENSE`.

Validated by reproducing the failure building `gemm-f16 0.19.0` for
`aarch64-unknown-linux-gnu` with Rust 1.101.0 before the patch and confirming
the same build and the workspace-patched `gemm-f16` succeed afterward. Cross
`cargo check` of the full workspace still needs an aarch64 C toolchain for
`aws-lc-sys`; native ARM CI covers the end-to-end build. Remove the patch once
a fixed `gemm-common` release is available.
