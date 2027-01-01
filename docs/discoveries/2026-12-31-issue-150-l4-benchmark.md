# Discoveries: issue #150, first L4 benchmark

- **CI failure on the GPU worker stack:** `sap-gpu-worker` was the only crate inheriting
  `[workspace.lints]`, so it alone ran clippy's `cargo` group. Those lints inspect the whole
  dependency graph. With `-Dwarnings`, other crates' missing metadata and duplicate transitive
  versions failed this crate. It now lists the same lints without that group.
- **Hidden behind that noise:**
  - `sap` did not compile with `gpu-transcribe`, the feature `Dockerfile.gpu` uses.
    `run_child_loop` reads on its own thread since cancellation was added, so it needs a
    `Send` reader, and `main.rs` passed a `StdinLock`.
  - `GpuHealthSnapshot::has_models` was a `const fn` using `BTreeMap::is_empty`, which is not
    const in Rust 1.100. `Dockerfile.gpu` names 1.99.1, so the image relied on
    `rust-toolchain.toml` pulling a newer stable.
  - Two smaller clippy errors in `sap-gpu-worker`.
- **Live audio lost after a reconnect:** restoring a live track closed the decoder's input to
  flush it, then returned that decoder to the session, which dropped all later audio from the
  live transcript. Two `live_streaming` tests caught it, but never ran because of the lint
  errors above. Restoring now drains until the decoder is quiet and leaves it open.
- **Model source:** the Q8_0 GGUF checksum was read from the Hugging Face file page and its
  model API, which agree. The file itself was not downloaded in this environment, which can't
  reach Hugging Face. `scripts/fetch-models.sh` and `sap gpu-bench` both check it.
- **`gpu_memory_mb = 6144` is an estimate.** Replace it with the peak from `gpu.csv`.
- **No signed-in instance:** results come back through signed S3 URLs, so the benchmark needs
  no IAM role. `aws s3 presign` can't sign uploads, which is why the runner uses boto3.
- **Not validated here:** the CUDA image build, real model weights, and a real AWS launch.
