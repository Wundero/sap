# PR stack merge integration — 2026-12-31

Merging the open PR stacks surfaced several cross-PR integration issues that were
fixed on `main` after the individual PR checks:

- **#156 + #181:** `sap-tinyasr` constructs `Utterance` without the new `echo` field
  added by #181; constructors now set `echo: None`.
- **#180 + #193:** `sap-asr-eval` test fixtures predated key-term/`RunRecord` fields; test
  constructors now initialize `keyterms`, `keyterm_policy`, `keyterm_results`, and
  `e2e_failed_conditions`.
- **#163/#164/#166 + #181:** shared `Utterance`/`Transcript`/`AppState` fields needed
  combined initializers during rebase; all generated SDK `api-types.ts`/`zod.ts` copies
  were kept identical and checked by generated tests.
- **#194–#199:** `/local` now combines explicit server-free transcription + speech exports
  (never `export * from "./local"`), and the bundle guard covers the combined entry.
- **#160 + #162:** the removed Python `vllm-qwen3-asr` service was still referenced by the
  image-publishing matrix and ARM docs/tests; the GPU matrix now publishes
  `sap-server-gpu` from `services/sap/Dockerfile.gpu` instead.
- **#102:** setuptools 84.1.0 was rejected because `resemble-perth` imports the removed
  `pkg_resources`; the `setuptools<81` constraint and lock pin were retained and documented.
- **#162:** `gemm-common 0.19.0` omitted `#[target_feature(enable = "fp16")]` on four
  aarch64 inline-asm helpers; a small vendored patch keeps runtime feature detection and
  compiles under Rust 1.101.
- **Pre-existing `sap-e2e` build:** `FakeDiarizer` still used the old `&[f32]` signature;
  updated to the current `Diarizer` trait.
